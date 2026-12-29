//! The Worker in Cloudflare's own runtime, `workerd`, in front of a running muztazh. Only Cloudflare's cache is missing
//! here.

#[expect(dead_code, reason = "some of it is for the formats' own tests")]
mod support;
#[path = "support/crates.rs"]
mod world;

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{SocketAddr, TcpListener};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, UNIX_EPOCH};

use support::{Mood, Muztazh};
use world::{ASK_FILE, ASK_INDEX, FILE, INDEX, World, add, cargo, index, passed, sha256, token, world};

const CONFIG: &str = "/cargo/index/config.json";

struct Edge {
    world: World,
    server: Muztazh,
    /// What clients see.
    worker: Muztazh,
    /// The Worker's own token, and a client's.
    own: String,
    client: String,
}

/// `$WORKERD`, or the one on the `PATH`.
fn workerd() -> Command {
    Command::new(std::env::var_os("WORKERD").unwrap_or_else(|| "workerd".into()))
}

fn edge(name: &str) -> Edge {
    let world = world(name);
    let tokens = world.dir.join("tokens");
    let (own, client) = (add(&tokens, "edge"), add(&tokens, "ci"));
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("its address");
    let url = format!("http://{address}");
    let server = world.muztazh(&["--tokens", tokens.to_str().unwrap(), "--edge", "edge", "--url", &url]);
    let worker = start(&world.dir.join("edge"), listener, server.address, &own);
    Edge { world, server, worker, own, client }
}

fn start(dir: &Path, listener: TcpListener, server: SocketAddr, own: &str) -> Muztazh {
    let address = listener.local_addr().expect("its address");
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("edge-target");
    muztazh_edge_build::build(&target, dir).expect("the Worker");
    let modules = muztazh_edge_build::FILES.map(|file| {
        let kind = if file.rsplit('.').next() == Some("wasm") { "wasm" } else { "esModule" };
        format!("(name = \"{file}\", {kind} = embed \"{file}\")")
    });
    let config = format!(
        "using Workerd = import \"/workerd/workerd.capnp\";\n\
         const config :Workerd.Config = (\n\
         services = [(name = \"edge\", worker = (modules = [{}], compatibilityDate = \"2026-12-01\",\n\
         bindings = [(name = \"EDGE_TOKEN\", text = \"{own}\")], globalOutbound = \"server\")),\n\
         (name = \"server\", external = (address = \"{}\", http = ()))],\n\
         sockets = [(name = \"http\", http = (), service = \"edge\")]);\n",
        modules.join(", "),
        server
    );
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
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert!(line.contains("listen"), "{line}");
    Muztazh { child, address }
}

#[test]
fn cargo_builds_through_the_worker() {
    let edge = edge("edge-cargo");
    let (home, app) = edge.world.project("app", &edge.worker);
    let run = |token: &str| cargo(&home, &app).env("CARGO_REGISTRIES_MUZTAZH_TOKEN", token).args(["run", "--quiet"]).output().unwrap();
    let refused = run("mzt_wrong");
    assert!(!refused.status.success() && edge.world.registry.asked_at_all() == 0, "{}", String::from_utf8_lossy(&refused.stderr));
    passed(&run(&edge.client));
    assert_eq!(edge.world.registry.asked(FILE), 1);
}

#[test]
fn the_worker_answers_as_the_server_does() {
    let edge = edge("edge-answers");
    let ask = |method: &str, path: &str, headers: &[(&str, &str)]| {
        let mut all = vec![("authorization", edge.client.as_str())];
        all.extend(headers);
        edge.worker.ask(method, path, &all)
    };
    let whole = ask("GET", ASK_FILE, &[]);
    assert_eq!((whole.status, &whole.body), (200, &edge.world.file));
    assert_eq!(whole.header("content-length"), edge.world.file.len().to_string());
    assert_eq!((whole.header("cache-control"), whole.header("x-cache")), ("private, max-age=31536000, immutable", "miss"));
    let etag = whole.header("etag");
    assert_eq!(etag, format!("\"{}\"", sha256(&whole.body)));
    let part = ask("GET", ASK_FILE, &[("range", "bytes=10-19"), ("if-range", etag)]);
    assert_eq!((part.status, part.body.as_slice()), (206, &whole.body[10..20]));
    let same = ask("GET", ASK_FILE, &[("if-none-match", etag)]);
    assert_eq!((same.status, same.body.len()), (304, 0));
    let head = ask("HEAD", ASK_FILE, &[]);
    assert_eq!((head.status, head.header("content-length"), head.body.len()), (200, whole.header("content-length"), 0));
    // A query would be another entry in the cache.
    assert_eq!(ask("GET", &format!("{ASK_FILE}?x=1"), &[]).body, whole.body);
    assert_eq!((ask("POST", ASK_FILE, &[]).status, ask("GET", "/cargo/index/no/pe/nope", &[]).status), (405, 404));
    edge.world.registry.mood(Mood::Down);
    let down = ask("GET", "/cargo/index/ot/he/other", &[]);
    assert_eq!((down.status, down.header("cache-control")), (502, "no-store"));
}

#[test]
fn only_a_clients_own_token_gets_anything() {
    let edge = edge("edge-tokens");
    assert_eq!(edge.worker.get("/healthz", &[]).body, b"ok\n");
    let sum = sha256(edge.client.as_bytes());
    let (own, client) = (edge.own.as_str(), edge.client.as_str());
    for headers in [
        vec![],
        vec![("authorization", "Bearer mzt_wrong")],
        // The Worker's own is no client's.
        vec![("authorization", own)],
        vec![("authorization", own), ("x-muztazh-token", &sum)],
        vec![("x-muztazh-token", &sum)],
    ] {
        let answer = edge.worker.get(ASK_FILE, &headers);
        assert_eq!((answer.status, answer.header("cache-control")), (401, "no-store"), "{headers:?}");
        assert_ne!(answer.header("www-authenticate"), "");
    }
    assert_eq!(edge.world.registry.asked_at_all(), 0);
    // The list isn't for clients, in any spelling.
    for path in ["/tokens", "/%74okens", "//tokens", "/tokens/", "/cargo/../tokens", "/tokens?x"] {
        for port in [&edge.worker, &edge.server] {
            assert_eq!(port.get(path, &[("authorization", client)]).status, 404, "{path}");
        }
    }
}

#[test]
fn the_server_lets_only_the_workers_answers_into_the_shared_cache() {
    let edge = edge("edge-shared");
    let sum = sha256(edge.client.as_bytes());
    let keep = |headers: &[(&str, &str)]| edge.server.get(ASK_INDEX, headers).header("cache-control").to_owned();
    let (own, client) = (("authorization", edge.own.as_str()), ("authorization", edge.client.as_str()));
    assert_eq!(keep(&[own, ("x-muztazh-token", &sum)]), "public, max-age=300");
    assert_eq!(keep(&[client]), "private, max-age=300");
    assert_eq!(keep(&[client, ("x-muztazh-token", &sum)]), "private, max-age=300");
    // The first thing that cargo asks for.
    let config = |headers: &[(&str, &str)]| edge.server.get(CONFIG, headers).header("cache-control").to_owned();
    assert_eq!(config(&[own, ("x-muztazh-token", &sum)]), "public, max-age=300");
    assert_eq!(config(&[client]), "private, max-age=300");
    // For nobody, for itself, and for one it doesn't know.
    let itself = sha256(edge.own.as_bytes());
    for headers in [vec![own], vec![own, ("x-muztazh-token", &itself)], vec![own, ("x-muztazh-token", "x")]] {
        assert_eq!(edge.server.get(ASK_INDEX, &headers).status, 401, "{headers:?}");
    }
    let list = edge.server.get("/tokens", &[own]);
    assert_eq!(list.header("cache-control"), "public, max-age=5, must-revalidate");
    let made = Duration::from_secs(list.header("x-muztazh-made").parse().unwrap());
    assert!(UNIX_EPOCH.elapsed().unwrap().abs_diff(made) < Duration::from_secs(10), "{made:?}");
    let list = String::from_utf8(list.body).unwrap();
    assert!(list.starts_with(&format!("- {sum} ")) && list.lines().count() == 1, "{list}");
}

#[test]
fn a_file_cut_off_on_its_way_is_never_whole_behind_the_worker() {
    let edge = edge("edge-cut-off");
    let large: Vec<u8> = (0..1_000_000_u32).flat_map(u32::to_le_bytes).collect();
    edge.world.registry.put(INDEX, index(&[("1.0.0", &large)]));
    edge.world.registry.put(FILE, large.clone());
    let token = [("authorization", edge.client.as_str())];
    assert_eq!(edge.worker.get(ASK_INDEX, &token).status, 200);
    let sum = sha256(edge.client.as_bytes());
    let worker = [("authorization", edge.own.as_str()), ("x-muztazh-token", &sum)];
    for (end, whole) in [(Mood::CutsOff, false), (Mood::Well, true)] {
        edge.world.registry.mood(Mood::Pauses);
        let mut begun = edge.worker.begin("GET", ASK_FILE, &token);
        begun.wait_for(1_000_000);
        // What isn't checked to its end isn't for the shared cache.
        let mut shared = edge.server.begin("GET", ASK_FILE, &worker);
        shared.wait_for(1_000);
        edge.world.registry.mood(end);
        let answer = begun.end();
        assert_eq!((answer.status, answer.header("content-length")), (200, large.len().to_string().as_str()));
        assert_eq!(answer.body == large, whole, "{} bytes", answer.body.len());
        assert_eq!(shared.end().header("cache-control"), "private, max-age=31536000, immutable");
        // Asked again after the fetch, with its second try, has ended.
        assert_eq!(edge.worker.get(ASK_FILE, &token).status, if whole { 200 } else { 502 });
    }
    assert_eq!(edge.server.get(ASK_FILE, &worker).header("cache-control"), "public, max-age=31536000, immutable");
}

#[test]
fn many_at_once_ask_a_new_worker() {
    let edge = edge("edge-many");
    let (good, bad) = ([("authorization", edge.client.as_str())], [("authorization", "mzt_wrong")]);
    std::thread::scope(|scope| {
        for at in 0..60 {
            let (edge, headers, want) = if at % 3 == 0 { (&edge, &bad, 401) } else { (&edge, &good, 200) };
            scope.spawn(move || assert_eq!(edge.worker.get(ASK_FILE, headers).status, want));
        }
    });
    assert_eq!(edge.world.registry.asked(FILE), 1);
}

/// After a quiet time, which is when a Worker has an old list and many requests come at once.
#[test]
fn after_15_seconds_no_request_finds_an_old_list_of_tokens() {
    let edge = edge("edge-withdrawn");
    let status = |token: &str| edge.worker.get(ASK_FILE, &[("authorization", token)]).status;
    assert_eq!(status(&edge.client), 200);
    let tokens = edge.world.dir.join("tokens");
    assert!(token(&tokens, &["remove", "ci"]).status.success());
    let other = add(&tokens, "other");
    #[expect(clippy::disallowed_methods, reason = "the 15 seconds are what is promised, and asking meanwhile would end the quiet")]
    std::thread::sleep(Duration::from_secs(15));
    std::thread::scope(|scope| {
        for _ in 0..6 {
            // The Worker alone refuses who isn't in its list, so that each 200 is from one with the new list.
            scope.spawn(|| assert_eq!(status(&other), 200));
            scope.spawn(|| assert_eq!(status(&edge.client), 401));
        }
    });
}

#[test]
fn without_the_server_nobody_gets_a_wrong_answer() {
    let mut edge = edge("edge-alone");
    assert_eq!(edge.worker.get(CONFIG, &[("authorization", &edge.client)]).status, 200);
    edge.server.child.kill().unwrap();
    edge.server.child.wait().unwrap();
    // It has a list still: the good token gets a server error, never a 401 or a 404, and the wrong one its 401.
    assert_eq!(edge.worker.get(CONFIG, &[("authorization", &edge.client)]).status, 502);
    assert_eq!(edge.worker.get(CONFIG, &[("authorization", "mzt_wrong")]).status, 401);
    // A Worker that never had a list.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let new = start(&edge.world.dir.join("new"), listener, edge.server.address, &edge.own);
    let answer = new.get(CONFIG, &[("authorization", &edge.client)]);
    assert_eq!((answer.status, answer.header("cache-control")), (503, "no-store"));
}

/// As Cloudflare's cache may answer when the server is gone: with an old copy of the list, again and again.
#[test]
fn a_list_from_the_cache_is_good_for_an_hour_and_no_longer() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("edge-old-list");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cache = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = cache.local_addr().unwrap();
    let body = format!("- {} 2999-12-31\n", sha256(b"mzt_client"));
    let age = Arc::new(AtomicU64::new(0));
    let its_age = Arc::clone(&age);
    std::thread::spawn(move || {
        for stream in cache.incoming() {
            let mut stream = stream.unwrap();
            let lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let _ = lines.map_while(Result::ok).take_while(|line| !line.is_empty()).count();
            let made = UNIX_EPOCH.elapsed().unwrap().as_secs() - its_age.load(Relaxed);
            let size = body.len();
            // The same for a file: only whether it is answered matters.
            let head = format!("HTTP/1.1 200 OK\r\nx-muztazh-made: {made}\r\ncontent-length: {size}\r\nconnection: close\r\n");
            let _ = stream.write_all(format!("{head}\r\n{body}").as_bytes());
        }
    });
    for (minutes, want) in [(59, 200), (61, 503)] {
        age.store(minutes * 60, Relaxed);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let worker = start(&dir.join(minutes.to_string()), listener, address, "mzt_worker");
        for _ in 0..3 {
            assert_eq!(worker.get(ASK_FILE, &[("authorization", "mzt_client")]).status, want, "{minutes} minutes");
        }
    }
}
