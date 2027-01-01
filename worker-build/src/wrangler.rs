//! Cloudflare, by way of `wrangler`, which has its owner's sign-in.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use ureq::Agent;

use crate::deploy::{Cloudflare, Deployment, say};
use crate::seen::{self, GAP};
use crate::watch::{Ask, Question, Watch};

/// The Worker's name in `wrangler.toml`.
const NAME: &str = "muztazh";
/// An index that every registry has.
const INDEX: &str = "/cargo/index/se/rd/serde";
/// How long a change may take until all of Cloudflare has it.
const SPREAD: Duration = Duration::from_secs(90);
/// Longer than that, or a version could be watched that nobody gets yet.
const CALM: Duration = Duration::from_mins(2);
const LONGEST: Duration = Duration::from_mins(20);
/// How often it is tried to put a version back, and how long after the last time.
const TRIES: usize = 3;
const PAUSE: Duration = Duration::from_secs(5);
/// How long `wrangler tail` has to sign off.
const END: Duration = Duration::from_secs(10);
/// What it says when its connection is gone.
const LOST: &str = "connection lost";

pub(crate) struct Wrangler {
    /// Where `wrangler.toml` is.
    directory: PathBuf,
    address: String,
    /// A client's token, to ask for a package before any client does.
    token: Option<String>,
    watched: Option<(Watch, Tail)>,
    asked: usize,
}

impl Wrangler {
    pub(crate) fn new(directory: PathBuf, address: String, token: Option<String>) -> Wrangler {
        Wrangler { directory, address, token, watched: None, asked: 0 }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("wrangler");
        command.args(args).current_dir(&self.directory).env("WRANGLER_SEND_METRICS", "false").env_remove("MUZTAZH_TOKEN");
        command.stdin(Stdio::null());
        command
    }

    /// Says what to do if `wrangler` isn't there or isn't signed in. What else may be wrong, the deploy itself finds out.
    pub(crate) fn can_deploy(&self) -> Result<(), String> {
        let out = self.command(&["whoami"]).output().map_err(|error| not_started(&error))?;
        let said = [out.stdout, out.stderr].map(|said| String::from_utf8_lossy(&said).into_owned()).concat();
        signed_in(&said)
    }

    /// What it printed, if it did what it was told.
    fn run(&self, args: &[&str]) -> Result<String, String> {
        let out = self.command(args).output().map_err(|error| not_started(&error))?;
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        if out.status.success() {
            return Ok(said);
        }
        Err(format!("wrangler {}: {}\n{said}{}", args.join(" "), out.status, String::from_utf8_lossy(&out.stderr)))
    }

    /// This path with a number that no other request has, so that it is known again in what is seen.
    fn marked(&mut self, path: &str) -> String {
        self.asked += 1;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        format!("{path}?deploy={now}-{}", self.asked)
    }

    fn health(&mut self) -> Question<'static> {
        Question { path: self.marked("/healthz"), token: None, is_post: false, wanted: 200 }
    }

    fn watched(&self) -> Result<&Watch, String> {
        self.watched.as_ref().map(|(watch, _)| watch).ok_or_else(|| "nothing is watched".to_owned())
    }
}

fn not_started(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => {
            "there is no `wrangler` on the PATH: install it (https://developers.cloudflare.com/workers/wrangler/install-and-update/)"
                .to_owned()
        }
        _ => format!("wrangler: {error}"),
    }
}

/// From what `wrangler whoami` said. It doesn't always fail when nobody is signed in.
fn signed_in(said: &str) -> Result<(), String> {
    // Not "not logged in": it says that too when it can't reach who would know.
    let said = said.to_lowercase();
    if said.contains("not authenticated") || said.contains("token has expired and could not be refreshed, and") {
        return Err("`wrangler` isn't signed in to Cloudflare: run `wrangler login`, or set CLOUDFLARE_API_TOKEN".to_owned());
    }
    Ok(())
}

/// Asks this version, as long as it is in use at all.
struct Asker {
    agent: Agent,
    address: String,
    version: String,
}

impl Asker {
    fn new(address: &str, version: &str) -> Asker {
        let config = Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).max_redirects(0).http_status_as_error(false);
        Asker { agent: config.build().new_agent(), address: address.to_owned(), version: version.to_owned() }
    }
}

impl Ask for Asker {
    fn ask(&mut self, question: &Question) -> Result<u16, String> {
        let method = if question.is_post { "POST" } else { "GET" };
        let mut request = ureq::http::Request::builder().uri(format!("{}{}", self.address, question.path)).method(method);
        request = request.header("cloudflare-workers-version-overrides", format!("{NAME}=\"{}\"", self.version));
        if let Some(token) = question.token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.body(()).map_err(|error| error.to_string())?;
        self.agent.run(request).map(|response| response.status().as_u16()).map_err(|error| error.to_string())
    }
}

impl Cloudflare for Wrangler {
    fn deployments(&self) -> Result<Vec<Deployment>, String> {
        deployments(&self.run(&["deployments", "list", "--json"])?)
    }

    fn upload(&self, message: &str) -> Result<String, String> {
        let said = self.directory.join("../target/cloudflare/upload.ndjson");
        match std::fs::remove_file(&said) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {error}", said.display())),
            _ => {}
        }
        let out = self.command(&["versions", "upload", "--message", message]).env("WRANGLER_OUTPUT_FILE_PATH", &said).output();
        let out = out.map_err(|error| format!("wrangler: {error}"))?;
        let text = std::fs::read_to_string(&said).unwrap_or_default();
        uploaded(&text).filter(|_| out.status.success()).ok_or_else(|| {
            format!(
                "wrangler versions upload: {}\n{}{}",
                out.status,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }

    fn split(&self, shares: &[(&str, u8)], message: &str) -> Result<(), String> {
        let shares: Vec<_> = shares.iter().map(|(version, share)| format!("{version}@{share}%")).collect();
        let mut args = vec!["versions", "deploy", "--yes", "--name", NAME, "--message", message];
        args.extend(shares.iter().map(String::as_str));
        self.run(&args).map(drop)
    }

    fn put_back(&self, version: &str, message: &str) -> Result<(), String> {
        let (all, now) = (format!("{version}@100%"), "--durable-objects-code-update-mode");
        let args = ["versions", "deploy", "--yes", "--name", NAME, "--message", message, now, "immediate", &all];
        let once = || {
            self.run(&args)?;
            match self.deployments()?.pop() {
                Some(newest) if newest.alone() == Some(version) => Ok(()),
                other => Err(format!("Cloudflare says {other:?}")),
            }
        };
        tries(PAUSE, once)
    }

    fn try_out(&mut self, version: &str) -> Result<(), String> {
        let command = self.command(&["tail", NAME, "--format", "json", "--version-id", version]);
        let (tail, events) = Tail::start(command)?;
        let again = Duration::from_secs(2);
        let watch = Watch { events, version: version.to_owned(), calm: CALM, longest: LONGEST, spread: SPREAD, again };
        let token = self.token.clone();
        let mut questions = vec![
            self.health(),
            Question { path: self.marked(INDEX), token: None, is_post: false, wanted: 401 },
            Question { path: self.marked("/token"), token: Some("junk"), is_post: true, wanted: 401 },
        ];
        if token.is_some() {
            questions.push(Question { path: INDEX.to_owned(), token: token.as_deref(), is_post: false, wanted: 200 });
        } else {
            say(&format!("{version}: is asked for no package, as MUZTAZH_TOKEN isn't set"));
        }
        watch.answers(&questions, &mut Asker::new(&self.address, version))?;
        self.watched = Some((watch, tail));
        Ok(())
    }

    fn watch(&mut self, version: &str, enough: usize) -> Result<usize, String> {
        let last = self.health();
        self.watched()?.clients(enough, &last, &mut Asker::new(&self.address, version))
    }
}

/// Does this until it is done, a few times at most.
fn tries(pause: Duration, mut once: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    let mut done = once();
    for _ in 1..TRIES {
        if done.is_ok() {
            break;
        }
        rest(pause);
        done = once();
    }
    done
}

#[expect(clippy::disallowed_methods, reason = "nothing says when a network is there again, or that a process has ended")]
fn rest(pause: Duration) {
    std::thread::sleep(pause);
}

/// `wrangler tail`, which runs until this is dropped.
struct Tail(Child);

impl Tail {
    fn start(mut command: Command) -> Result<(Tail, Receiver<Value>), String> {
        let child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
        let mut tail = Tail(child.map_err(|error| format!("wrangler: {error}"))?);
        let (Some(out), Some(errors)) = (tail.0.stdout.take(), tail.0.stderr.take()) else {
            return Err("wrangler tail: no output".to_owned());
        };
        let (sender, events) = channel();
        let gaps = sender.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                let _ = writeln!(std::io::stderr(), "{line}");
                // It connects again by itself, and what happened meanwhile isn't told.
                if line.contains(LOST) && gaps.send(json!({"event": {"type": GAP}})).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            let all = serde_json::Deserializer::from_reader(BufReader::new(out)).into_iter::<Value>();
            // The other thread may go on, so that it ended must be said.
            all.map_while(Result::ok).all(|event| sender.send(event).is_ok()) && sender.send(json!({"event": {"type": seen::END}})).is_ok()
        });
        Ok((tail, events))
    }
}

impl Drop for Tail {
    fn drop(&mut self) {
        self.end(END);
    }
}

impl Tail {
    /// `wrangler` only starts another process, which goes on without it, and Cloudflare allows ten that watch. The other one
    /// signs off when it is asked to end, and `wrangler` ends with it.
    fn end(&mut self, within: Duration) {
        if !matches!(self.0.try_wait(), Ok(None)) {
            return;
        }
        let id = self.0.id().to_string();
        let to_its_child = |signal: &str| Command::new("pkill").args([signal, "-P", &id]).status().is_ok_and(|status| status.success());
        let start = Instant::now();
        if to_its_child("-TERM") {
            while start.elapsed() < within && matches!(self.0.try_wait(), Ok(None)) {
                rest(within / 100);
            }
        }
        if matches!(self.0.try_wait(), Ok(None)) {
            to_its_child("-KILL");
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn deployments(text: &str) -> Result<Vec<Deployment>, String> {
    let cant = || format!("wrangler deployments list: {text}");
    let mut all: Vec<Value> = serde_json::from_str(text).map_err(|_| cant())?;
    all.sort_by_key(|one| one["created_on"].as_str().unwrap_or_default().to_owned());
    let share = |one: &Value| Some((one["version_id"].as_str()?.to_owned(), one["percentage"].as_f64()?));
    let read = |one: &Value| {
        let message = one["annotations"]["workers/message"].as_str().unwrap_or_default().to_owned();
        Some(Deployment {
            id: one["id"].as_str()?.to_owned(),
            shares: one["versions"].as_array()?.iter().map(share).collect::<Option<_>>()?,
            message,
        })
    };
    all.iter().map(read).collect::<Option<_>>().ok_or_else(cant)
}

/// The version's name in what `wrangler versions upload` notes, a line for each thing it did.
fn uploaded(text: &str) -> Option<String> {
    let mut lines = text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok());
    Some(lines.find(|line| line["type"] == "version-upload")?["version_id"].as_str()?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deployments_are_read_whatever_their_order() {
        let text = r#"[{"id": "2", "versions": [{"version_id": "b", "percentage": 87.5}, {"version_id": "c", "percentage": 12.5}], "created_on": "2027-01-01T16:09:44.999039Z"},
            {"id": "1", "versions": [{"version_id": "a", "percentage": 100}], "annotations": {"workers/message": "main 1"}, "created_on": "2027-01-01T15:03:33.676353Z"}]"#;
        let all = deployments(text).unwrap();
        assert!(all[0].alone() == Some("a") && all[0].message == "main 1", "{all:?}");
        assert!(all[1].alone().is_none() && all[1].shares == [("b".to_owned(), 87.5), ("c".to_owned(), 12.5)], "{all:?}");
        assert!(all[0].id == "1" && all[1].id == "2", "{all:?}");
        for wrong in ["", "{}", r#"[{"id": "1", "versions": [{"version_id": "a"}]}]"#, r#"[{"versions": []}]"#, "[{}]"] {
            deployments(wrong).unwrap_err();
        }
    }

    #[test]
    fn the_uploads_name_is_found() {
        let text = "{\"type\":\"wrangler-session\"}\n{\"type\":\"version-upload\",\"worker_name\":\"muztazh\",\"version_id\":\"a-b\"}\n";
        assert_eq!(uploaded(text).as_deref(), Some("a-b"));
        assert_eq!(uploaded("{\"type\":\"wrangler-session\"}\n"), None);
    }

    #[test]
    fn a_tokens_owner_keeps_it() {
        let wrangler = Wrangler::new(PathBuf::from("."), String::new(), Some("mzt_x".to_owned()));
        let command = wrangler.command(&["--version"]);
        assert!(command.get_envs().any(|(name, value)| name == "MUZTAZH_TOKEN" && value.is_none()), "{command:?}");
    }

    #[test]
    fn a_missing_or_signed_out_wrangler_is_named_with_what_to_do() {
        let missing = not_started(&std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(missing.contains("no `wrangler` on the PATH: install it"), "{missing}");
        for said in [
            "You are not authenticated. Please run `wrangler login`.\n",
            "Not logged in. Your auth token has expired and could not be refreshed, and\n",
        ] {
            let out = signed_in(said).unwrap_err();
            assert!(out.contains("run `wrangler login`, or set CLOUDFLARE_API_TOKEN"), "{out}");
        }
        assert!(signed_in("You are logged in with an API Token.\n").is_ok());
    }

    #[test]
    fn it_is_tried_three_times() {
        for (fails, done) in [(0, 1), (2, 3), (9, 3)] {
            let mut tried = 0;
            let once = || {
                tried += 1;
                if tried > fails { Ok(()) } else { Err("no".to_owned()) }
            };
            assert_eq!(tries(Duration::ZERO, once).is_ok(), fails < 3);
            assert_eq!(tried, done);
        }
    }

    /// As `wrangler` is: a process that starts another, and waits for it.
    fn tail(script: &str) -> (Tail, Receiver<Value>) {
        let mut command = Command::new("sh");
        command.args(["-c", "sh -c \"$1\" & wait; exit 0", "sh", script]);
        Tail::start(command).unwrap()
    }

    #[test]
    fn nothing_is_left_of_a_tail() {
        let (tail, events) = tail(r#"echo "{\"pid\": $$}"; exec sleep 60"#);
        let pid = events.recv().unwrap()["pid"].to_string();
        let is_there = || Command::new("kill").args(["-0", &pid]).stderr(Stdio::null()).status().unwrap().success();
        assert!(is_there());
        drop(tail);
        // Its output is closed, so it has ended.
        assert_eq!(events.recv().unwrap()["event"]["type"], seen::END);
        events.recv().unwrap_err();
        assert!(!is_there());
    }

    #[test]
    fn what_cant_be_read_ends_it_though_it_goes_on() {
        let (_tail, events) = tail("echo '{} no JSON'; exec sleep 60");
        assert_eq!(events.recv().unwrap(), json!({}));
        assert_eq!(events.recv().unwrap()["event"]["type"], seen::END);
    }

    #[test]
    fn what_doesnt_end_by_itself_is_ended() {
        let (mut tail, events) = tail("trap '' TERM; echo '{}'; exec sleep 60");
        events.recv().unwrap();
        let start = Instant::now();
        tail.end(Duration::from_millis(50));
        // Its output is closed, so it has ended, though nobody may have asked for its status yet.
        assert_eq!(events.recv_timeout(Duration::from_secs(5)).unwrap()["event"]["type"], seen::END);
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    }

    #[test]
    fn a_lost_connection_is_a_gap() {
        let (_tail, events) =
            tail("echo Banner >&2; echo 'Tail connection lost. Reconnecting (attempt 1 of 5) in 1s...' >&2; exec sleep 60");
        assert_eq!(events.recv().unwrap()["event"]["type"], GAP);
    }
}
