//! Tokens for jobs of GitHub Actions, with a GitHub on this machine that signs proofs as the real one does.

#[expect(dead_code, reason = "some of it is for the formats' tests")]
mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256};
use serde_json::{Value, json};
use support::r2::base64;
use support::worker::{Worker, token};
use support::world::{World, cargo, passed, world};
use support::{Answer, Mood, Registry};

const CONFIG: &str = "/cargo/index/config.json";
const KEYS: &str = "/.well-known/jwks";
/// The address of a Worker that is asked with `Muztazh::ask`.
const HERE: &str = "http://x";
const LINE: &str = "github 7 tea/pot\n";

struct GitHub {
    server: Registry,
    key: KeyPair,
}

fn base64_url(bytes: &[u8]) -> String {
    base64(bytes).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

fn new_key() -> KeyPair {
    KeyPair::generate(KeySize::Rsa2048).unwrap()
}

fn seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

impl GitHub {
    fn start() -> GitHub {
        let (server, key) = (Registry::start(), new_key());
        // RSAPublicKey in DER: two heads of 4 bytes, a zero, the 256 bytes of the modulus, and 65537.
        let modulus = &key.public_key().as_ref()[9..265];
        let other = json!({ "kid": "elliptic", "kty": "EC", "crv": "P-256", "x": "x", "y": "y" });
        let broken = json!({ "kid": "broken", "kty": "RSA", "n": "?", "e": "?" });
        let ours = json!({ "kid": "one", "kty": "RSA", "alg": "RS256", "use": "sig", "n": base64_url(modulus), "e": "AQAB" });
        server.put(KEYS, json!({ "keys": [other, broken, ours] }).to_string());
        GitHub { server, key }
    }

    fn claims(&self, audience: &str) -> Value {
        let now = seconds();
        json!({
            "iss": self.server.url, "aud": audience, "exp": now + 300, "nbf": now - 5, "iat": now,
            "sub": "repo:tea/pot:ref:refs/heads/main", "repository": "tea/pot", "repository_owner_id": "7",
        })
    }

    fn proof(&self, claims: &Value) -> String {
        signed(&self.key, "one", claims)
    }

    fn worker(&self, world: &World, line: &str) -> Worker {
        let worker = world.worker(&[("GITHUB_PROOFS", &self.server.url), ("SHOW_METRICS", "yes")]);
        let list = std::fs::read_to_string(world.dir.join("tokens")).unwrap();
        worker.r2.put("tokens", format!("{list}{line}"));
        worker
    }
}

fn signed(key: &KeyPair, name: &str, claims: &Value) -> String {
    let head = json!({ "typ": "JWT", "alg": "RS256", "kid": name });
    let text = [&head, claims].map(|part| base64_url(part.to_string().as_bytes())).join(".");
    let mut signature = vec![0; key.public_modulus_len()];
    key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), text.as_bytes(), &mut signature).unwrap();
    format!("{text}.{}", base64_url(&signature))
}

fn exchange(worker: &Worker, proof: &str) -> Answer {
    worker.muztazh.ask("POST", "/token", &[("authorization", &format!("Bearer {proof}"))])
}

fn text(answer: &Answer) -> &str {
    std::str::from_utf8(&answer.body).unwrap().trim()
}

fn status(worker: &Worker, token: &str) -> u16 {
    worker.muztazh.get(CONFIG, &[("authorization", token)]).status
}

#[test]
fn a_job_gets_a_token_until_its_repository_is_taken_off_the_list() {
    let world = world("jobs-token");
    let (github, file) = (GitHub::start(), world.ask_file());
    let worker = github.worker(&world, LINE);
    let answer = exchange(&worker, &github.proof(&github.claims(HERE)));
    assert_eq!((answer.status, answer.header("cache-control")), (200, "no-store"), "{}", text(&answer));
    let token = text(&answer).to_owned();
    let (until, rest) = token.strip_prefix("mzj_").unwrap().split_once('_').unwrap();
    assert!((21_500..=21_600).contains(&(until.parse::<u64>().unwrap() - seconds())) && rest.starts_with("tea/pot_"), "{token}");
    // In each client's way, and counted as this repository's.
    let basic = format!("Basic {}", base64(format!("muztazh:{token}").as_bytes()));
    for way in [&token, &format!("Bearer {token}"), &basic] {
        let answer = worker.muztazh.get(&file, &[("authorization", way)]);
        assert_eq!((answer.status, &answer.body), (200, &world.file));
        let points: Value = serde_json::from_str(answer.header("x-metrics")).unwrap();
        assert_eq!(points[0]["blobs"][0], "tea/pot");
    }
    // A second one doesn't ask GitHub for its keys again, and is as good.
    let other = exchange(&worker, &github.proof(&github.claims(HERE)));
    assert_eq!((status(&worker, text(&other)), github.server.asked(KEYS)), (200, 1));
    // The key that signs them isn't where files are.
    let is_known = |key: &String| key == "tokens" || key.starts_with("cargo/") || key.starts_with("files/");
    assert!(worker.r2.keys("").iter().all(is_known), "{:?}", worker.r2.keys(""));
    // What somebody makes of it is nothing.
    let mac = &token[token.len() - 64..];
    let later = until.parse::<u64>().unwrap() + 1;
    for wrong in [
        format!("mzj_{later}_tea/pot_{mac}"),
        format!("mzj_{until}_tea/cup_{mac}"),
        format!("mzj_{until}_tea/pot_{}", "0".repeat(64)),
        format!("mzj_99999999999_tea/pot_{mac}"),
        token[4..].to_owned(),
    ] {
        assert_eq!(status(&worker, &wrong), 401, "{wrong}");
    }
    let ended = worker.muztazh.get(CONFIG, &[("authorization", &format!("mzj_1000_tea/pot_{mac}"))]);
    assert_eq!((ended.status, text(&ended)), (401, "a job's token is good for 6 hours, and this one's are over"));
    worker.r2.put("tokens", "github 7 tea/cup\n");
    let start = Instant::now();
    while status(&worker, &token) != 401 {
        assert!(start.elapsed() < Duration::from_secs(11));
        std::thread::park_timeout(Duration::from_millis(50));
    }
}

#[test]
fn only_what_github_signed_for_here_gets_a_token() {
    let world = world("jobs-refused");
    let github = GitHub::start();
    let worker = github.worker(&world, "github 7 tea/*\n");
    let with = |name: &str, value: Value| {
        let mut claims = github.claims(HERE);
        claims[name] = value;
        claims
    };
    for claims in [
        with("aud", "https://crates.io".into()),
        with("iss", "https://example.com".into()),
        with("exp", (seconds() - 100).into()),
        with("nbf", (seconds() + 100).into()),
    ] {
        assert_eq!(exchange(&worker, &github.proof(&claims)).status, 401, "{claims}");
    }
    for junk in ["", "x", "a.b.c", "mzt_x", &worker.token] {
        assert_eq!(exchange(&worker, junk).status, 401, "{junk}");
    }
    // None of these is worth asking GitHub for.
    assert_eq!(github.server.asked_at_all(), 0);
    let (stranger, good) = (new_key(), github.claims(HERE));
    let mut cut = github.proof(&good);
    cut.truncate(cut.len() - 4);
    // The first one makes the Worker ask for the keys, so that it can say that there is none with this name.
    for proof in [signed(&github.key, "two", &good), signed(&stranger, "one", &good), cut] {
        let answer = exchange(&worker, &proof);
        assert_eq!((answer.status, text(&answer)), (401, "GitHub didn't sign that proof"));
    }
    // A moment later it can't: GitHub may have a new key.
    for name in ["two", "broken"] {
        let answer = exchange(&worker, &signed(&github.key, name, &good));
        assert_eq!((answer.status, text(&answer)), (503, "muztazh can't check tokens now"));
    }
    // A name that GitHub doesn't know makes nobody ask it each time.
    assert_eq!(github.server.asked(KEYS), 1);
    // Signed, but the name is somebody else's now, or was never listed.
    for (name, value) in [("repository_owner_id", "8"), ("repository", "cups/pot")] {
        let answer = exchange(&worker, &github.proof(&with(name, value.into())));
        assert!(answer.status == 403 && text(&answer).starts_with("the list of tokens has no line `github "), "{}", text(&answer));
    }
    assert_eq!(exchange(&worker, &github.proof(&good)).status, 200);
    // Nothing else is changed by a POST, or got with a proof.
    assert_eq!(worker.ask("POST", CONFIG, &[]).status, 405);
    assert_eq!(worker.muztazh.ask("POST", "/token", &[]).status, 401);
    assert_eq!(status(&worker, &github.proof(&good)), 401);
    assert_eq!(world.registry.asked_at_all(), 0);
}

#[test]
fn while_github_or_the_list_is_down_nobody_is_told_that_a_proof_is_wrong() {
    let world = world("jobs-down");
    let github = GitHub::start();
    let worker = github.worker(&world, LINE);
    github.server.mood(Mood::Down);
    assert_eq!(exchange(&worker, &github.proof(&github.claims(HERE))).status, 502);
    // Who sends more of them doesn't make it ask each time.
    let asked = github.server.asked(KEYS);
    for _ in 0..5 {
        assert_eq!(exchange(&worker, &github.proof(&github.claims(HERE))).status, 503);
    }
    assert_eq!(github.server.asked(KEYS), asked);
    github.server.mood(Mood::Well);
    let new = World { dir: world.dir.join("new"), registry: world.registry.clone(), file: world.file.clone() };
    let new = github.worker(&new, LINE);
    new.r2.down(true);
    assert_eq!(exchange(&new, &github.proof(&github.claims(HERE))).status, 503);
    // A list without a key says nothing about a proof either.
    let empty = GitHub::start();
    empty.server.put(KEYS, r#"{"keys":[]}"#);
    let other = World { dir: world.dir.join("other"), registry: world.registry.clone(), file: world.file.clone() };
    let other = empty.worker(&other, LINE);
    assert_eq!(exchange(&other, &empty.proof(&empty.claims(HERE))).status, 502);
}

/// What GitHub's runner gives a job that may ask for a proof.
struct Job {
    github: GitHub,
    home: PathBuf,
    env: PathBuf,
}

impl Job {
    fn setup(&self, client: &str, url: &str, with: &[(&str, &str)]) -> Output {
        self.github.server.put(
            &format!("/ask?v=1&audience={url}"),
            json!({ "count": 1, "value": self.github.proof(&self.github.claims(url)) }).to_string(),
        );
        std::fs::write(&self.env, "BEFORE=1\n").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_muztazh"));
        command.args(["setup", client, "--home"]).arg(&self.home).env("MUZTAZH_URL", url).env_remove("MUZTAZH_TOKEN");
        command.env("GITHUB_ACTIONS", "true").env("GITHUB_ENV", &self.env);
        command.env("ACTIONS_ID_TOKEN_REQUEST_URL", format!("{}/ask?v=1", self.github.server.url));
        command.env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "runners-own").envs(with.iter().copied()).output().unwrap()
    }

    fn next_steps(&self) -> String {
        std::fs::read_to_string(&self.env).unwrap()
    }
}

fn out(out: &Output) -> (String, String) {
    (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn setup_in_a_job_needs_no_token() {
    let world = world("jobs-setup");
    let github = GitHub::start();
    let worker = github.worker(&world, LINE);
    let (home, app) = world.project("app", &worker.muztazh);
    std::fs::remove_file(home.join("config.toml")).unwrap();
    let job = Job { github, home: home.clone(), env: world.dir.join("env") };
    let url = format!("http://{}", worker.muztazh.address);
    let done = job.setup("cargo", &url, &[]);
    passed(&done);
    let (said, errors) = out(&done);
    let next = job.next_steps();
    let token = next.strip_prefix("BEFORE=1\nMUZTAZH_TOKEN=").and_then(|rest| rest.strip_suffix('\n')).expect(&next);
    // The runner takes the line that hides it, and nothing else shows it.
    assert!(said.starts_with(&format!("::add-mask::{token}\ncargo uses {url} now")), "{errors}");
    assert_eq!((said.matches(token).count(), errors.contains(token)), (1, false));
    passed(&cargo(&home, &app).env("MUZTAZH_TOKEN", token).args(["run", "--quiet"]).output().unwrap());
    // One that the job has is used.
    let again = job.setup("gradle", &url, &[("MUZTAZH_TOKEN", token)]);
    passed(&again);
    assert_eq!((job.next_steps().as_str(), out(&again).0.contains("::add-mask::")), ("BEFORE=1\n", false));

    let is_set_up = |home: &Path| std::fs::read_to_string(home.join("config.toml")).unwrap_or_default().contains("muztazh");
    assert!(is_set_up(&home));
    // GitHub, or muztazh, is down: the build goes on without, and the job's page says so.
    for (mood, url) in [(Mood::Down, url.as_str()), (Mood::Well, "http://127.0.0.1:1")] {
        passed(&job.setup("cargo", worker_url(&worker).as_str(), &[]));
        job.github.server.mood(mood);
        let done = job.setup("cargo", url, &[]);
        passed(&done);
        assert!(out(&done).0.contains("::warning::cargo uses the public registries") && !is_set_up(&home), "{:?}", out(&done));
        job.github.server.mood(Mood::Well);
        assert_eq!(job.next_steps(), "BEFORE=1\n");
    }
    // As in a pull request from a fork.
    let stranger = job.setup("cargo", &url, &[("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "")]);
    passed(&stranger);
    assert_eq!(out(&stranger).0, "");
    // A step that can't pass the token on would leave the next ones without.
    let lost = job.setup("cargo", &url, &[("GITHUB_ENV", "/nowhere/env")]);
    assert!(!lost.status.success() && out(&lost).1.contains("GITHUB_ENV"), "{:?}", out(&lost));
}

fn worker_url(worker: &Worker) -> String {
    format!("http://{}", worker.muztazh.address)
}

#[test]
fn a_job_of_a_repository_that_isnt_listed_is_an_error() {
    let world = world("jobs-unlisted");
    let github = GitHub::start();
    let worker = github.worker(&world, "github 7 tea/cup\n");
    let job = Job { github, home: world.dir.join("home"), env: world.dir.join("env") };
    let done = job.setup("cargo", &worker_url(&worker), &[]);
    let (said, errors) = out(&done);
    assert!(
        !done.status.success() && errors.contains("gives this job no token: the list of tokens has no line `github 7 tea/pot`"),
        "{errors}"
    );
    assert_eq!((said.as_str(), job.next_steps().as_str()), ("", "BEFORE=1\n"));
}

/// A Worker with an issuer, `issuer/mek`, and its token.
fn with_issuer(world: &World, settings: &[(&str, &str)]) -> (Worker, String) {
    let worker = world.worker(&[settings, &[("SHOW_METRICS", "yes")]].concat());
    let file = world.dir.join("tokens");
    let issuer = support::worker::add(&file, "issuer/mek");
    worker.r2.put("tokens", format!("{}{LINE}", std::fs::read_to_string(file).unwrap()));
    (worker, issuer)
}

fn issue(worker: &Worker, issuer: &str, body: &str) -> Answer {
    worker.muztazh.post("/token", &[("authorization", &format!("Bearer {issuer}"))], body)
}

const TEA: &str = r#"{"repository":"tea/pot","seconds":120}"#;

#[test]
fn an_issuer_gets_tokens_for_its_jobs_and_nothing_else() {
    let world = world("issuer");
    let (worker, issuer) = with_issuer(&world, &[]);
    let answer = issue(&worker, &issuer, TEA);
    assert_eq!((answer.status, answer.header("cache-control")), (200, "no-store"), "{}", text(&answer));
    let list = std::fs::read_to_string(world.dir.join("tokens")).unwrap();
    let own = list.lines().find(|line| line.starts_with("issuer/mek ")).unwrap();
    assert!(own.ends_with(&format!(" {}", answer.header("x-issuer-until"))), "{own}: {}", answer.header("x-issuer-until"));
    let token = text(&answer).to_owned();
    let (until, rest) = token.strip_prefix("mzj_").unwrap().split_once('_').unwrap();
    assert!((115..=120).contains(&(until.parse::<u64>().unwrap() - seconds())) && rest.starts_with("mek+tea/pot_"), "{token}");
    let got = worker.muztazh.get(&world.ask_file(), &[("authorization", &token)]);
    assert_eq!((got.status, &got.body), (200, &world.file));
    let points: Value = serde_json::from_str(got.header("x-metrics")).unwrap();
    assert_eq!(points[0]["blobs"][0], "mek/tea/pot");
    // Crates only, and no other token.
    let plugin = worker.muztazh.get("/maven/central/a/b/1/b-1.jar", &[("authorization", &token)]);
    assert_eq!((plugin.status, text(&plugin)), (403, "muztazh-refused: this job's token is for crates"));
    assert_eq!(issue(&worker, &token, TEA).status, 401);
    // The issuer's own token gets no file, wherever it is sent.
    let own = worker.muztazh.get(CONFIG, &[("authorization", &issuer)]);
    assert_eq!((own.status, text(&own)), (403, "muztazh-refused: mek's own token only asks for the tokens of its jobs"));
    // Another client's asks for none.
    assert_eq!(issue(&worker, &worker.token, TEA).status, 401);
    let stranger = issue(&worker, &issuer, r#"{"repository":"cups/pot"}"#);
    assert_eq!((stranger.status, text(&stranger)), (403, "muztazh-refused: the list of tokens has no line for cups/pot"));
    for (body, why) in
        [("", "the body isn't like"), (r#"{"repository":"tea/pot","seconds":3601}"#, "a token is good for 60 to 3600 seconds")]
    {
        let answer = issue(&worker, &issuer, body);
        assert!(answer.status == 400 && text(&answer).starts_with(why), "{}", text(&answer));
    }
    // What somebody makes of one is nothing: another issuer, another repository, GitHub's, or for longer.
    let mac = &token[token.len() - 64..];
    for wrong in ["mek2+tea/pot", "mek+tea/cup", "tea/pot", "mek/tea/pot"].map(|whose| format!("mzj_{until}_{whose}_{mac}")) {
        assert_eq!(status(&worker, &wrong), 401, "{wrong}");
    }
    let ended = worker.muztazh.get(CONFIG, &[("authorization", &format!("mzj_1000_mek+tea/pot_{mac}"))]);
    assert_eq!((ended.status, text(&ended)), (401, "this job's token has ended"));
}

/// That a job's token isn't good any more, soon after the list is changed so.
fn ends(case: &str, change: impl Fn(&str) -> String) -> (Worker, String) {
    let world = world(case);
    let (worker, issuer) = with_issuer(&world, &[]);
    let token = text(&issue(&worker, &issuer, TEA)).to_owned();
    assert_eq!(status(&worker, &token), 200);
    let list = std::fs::read_to_string(world.dir.join("tokens")).unwrap();
    worker.r2.put("tokens", change(&format!("{list}{LINE}")));
    let start = Instant::now();
    while status(&worker, &token) != 401 {
        assert!(start.elapsed() < Duration::from_secs(11));
        std::thread::park_timeout(Duration::from_millis(50));
    }
    (worker, issuer)
}

#[test]
fn a_jobs_token_ends_with_its_issuer() {
    ends("issuer-gone", |list| list.replace("issuer/mek ", "issuer/cup "));
}

#[test]
fn a_jobs_token_ends_with_its_repository() {
    ends("issuer-repository-gone", |list| list.replace("tea/pot", "tea/cup"));
}

#[test]
fn a_jobs_token_ends_after_its_issuers_last_day() {
    let (worker, issuer) = ends("issuer-ended", |list| {
        let day = list.lines().find(|line| line.starts_with("issuer/mek ")).and_then(|line| line.rsplit(' ').next()).unwrap();
        list.replace(day, "2026-01-01")
    });
    let answer = issue(&worker, &issuer, TEA);
    assert_eq!((answer.status, text(&answer)), (401, "the token of issuer/mek was good until 2026-01-01"));
}

#[test]
fn nobody_is_told_that_a_token_is_wrong_while_the_list_cant_be_read() {
    let world = world("issuer-no-list");
    let (worker, issuer) = with_issuer(&world, &[]);
    worker.r2.down(true);
    assert_eq!(issue(&worker, &issuer, TEA).status, 503);
}

/// As mek runs it: nothing in a file, and the token in the environment of this one command.
#[test]
fn cargo_fetches_with_settings_from_its_command_line() {
    let world = world("issuer-cargo");
    let (worker, issuer) = with_issuer(&world, &[]);
    let (home, app) = world.project("app", &worker.muztazh);
    std::fs::remove_file(home.join("config.toml")).unwrap();
    let token = text(&issue(&worker, &issuer, TEA)).to_owned();
    let index = format!("registries.muztazh.index=\"sparse+{}/cargo/index/\"", worker_url(&worker));
    // By itself cargo has none for a registry that needs a token.
    let provider = "registries.muztazh.credential-provider=\"cargo:token\"";
    let settings = ["--config", "source.crates-io.replace-with=\"muztazh\"", "--config", &index, "--config", provider];
    // The repository's own settings could name a program that is run with the token, or a proxy. In another folder cargo
    // doesn't read them.
    std::fs::create_dir_all(app.join(".cargo")).unwrap();
    std::fs::write(app.join(".cargo/config.toml"), "[build]\nrustc = \"/nowhere/rustc\"\n[http]\nproxy = \"127.0.0.1:1\"\n").unwrap();
    let fetch = |dir: &Path| {
        let mut command = cargo(&home, dir);
        command.env("CARGO_REGISTRIES_MUZTAZH_TOKEN", &token).args(settings).arg("fetch").arg("--manifest-path");
        command.arg(app.join("Cargo.toml")).output().unwrap()
    };
    assert!(!fetch(&app).status.success());
    passed(&fetch(&home));
    std::fs::remove_dir_all(app.join(".cargo")).unwrap();
    let lock = std::fs::read_to_string(app.join("Cargo.lock")).unwrap();
    assert!(lock.contains("registry+https://github.com/rust-lang/crates.io-index") && !lock.contains("127.0.0.1"), "{lock}");
    // What it fetched does for the next commands, which have no token. They need the same settings.
    passed(&cargo(&home, &app).args(settings).args(["run", "--quiet", "--locked", "--offline"]).output().unwrap());
}

#[test]
fn the_command_line_keeps_and_shows_the_repositories() {
    let file = support::scratch("jobs-list").join("tokens");
    std::fs::write(&file, LINE).unwrap();
    // A client may have the same name as the word that a repository's line starts with.
    assert!(!token(&file, &["remove", "github"]).status.success());
    support::worker::add(&file, "github");
    let listed = out(&token(&file, &["list"])).0;
    assert!(listed.starts_with("github 20") && listed.ends_with("\ntea/pot on GitHub: a token for each job\n"), "{listed}");
    passed(&token(&file, &["remove", "github"]));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), LINE);
}
