//! Cloudflare, by way of `wrangler`, which has its owner's sign-in.

use std::io::BufReader;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::Agent;

use crate::deploy::{Cloudflare, Share};
use crate::seen::Seen;

/// The Worker's name in `wrangler.toml`.
const NAME: &str = "muztazh";
/// In which each version says at `/healthz` which one it is: `worker/src/lib.rs`.
const VERSION: &str = "x-muztazh-version";
/// An index that every registry has.
const INDEX: &str = "/cargo/index/se/rd/serde";
/// How long a change may take until all of Cloudflare has it.
const SPREAD: Duration = Duration::from_secs(90);
/// How long a version is watched at least, and how long its clients are waited for.
const WATCH: Duration = Duration::from_mins(1);
const WAIT: Duration = Duration::from_mins(20);

pub(crate) struct Wrangler {
    /// Where `wrangler.toml` is.
    pub(crate) directory: PathBuf,
    pub(crate) address: String,
    /// A client's token, to ask for a package before any client does.
    pub(crate) token: Option<String>,
    tail: Option<Tail>,
}

impl Wrangler {
    pub(crate) fn new(directory: PathBuf, address: String, token: Option<String>) -> Wrangler {
        Wrangler { directory, address, token, tail: None }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("wrangler");
        command.args(args).current_dir(&self.directory).env("WRANGLER_SEND_METRICS", "false").stdin(Stdio::null());
        command
    }

    /// What it printed, if it did what it was told.
    fn run(&self, args: &[&str]) -> Result<String, String> {
        let out = self.command(args).output().map_err(|error| format!("wrangler: {error}"))?;
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        if out.status.success() {
            return Ok(said);
        }
        Err(format!("wrangler {}: {}\n{said}{}", args.join(" "), out.status, String::from_utf8_lossy(&out.stderr)))
    }

    /// The status, and which version answered.
    fn ask(&self, path: &str, version: Option<&str>, token: Option<&str>, is_post: bool) -> Result<(u16, String), String> {
        let config = Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).max_redirects(0).http_status_as_error(false);
        let agent = config.build().new_agent();
        let mut request =
            ureq::http::Request::builder().uri(format!("{}{path}", self.address)).method(if is_post { "POST" } else { "GET" });
        if let Some(version) = version {
            request = request.header("cloudflare-workers-version-overrides", format!("{NAME}=\"{version}\""));
        }
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.body(()).map_err(|error| format!("{path}: {error}"))?;
        let response = agent.run(request).map_err(|error| format!("{path}: {error}"))?;
        let by = response.headers().get(VERSION).and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned();
        Ok((response.status().as_u16(), by))
    }
}

impl Cloudflare for Wrangler {
    fn deployments(&self) -> Result<Vec<Vec<Share>>, String> {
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

    fn split(&self, shares: &[Share], message: &str) -> Result<(), String> {
        let shares: Vec<_> = shares.iter().map(|(version, share)| format!("{version}@{share}%")).collect();
        let mut args = vec!["versions", "deploy", "--yes", "--name", NAME, "--message", message];
        args.extend(shares.iter().map(String::as_str));
        self.run(&args).map(drop)
    }

    fn put_back(&self, version: &str, message: &str) -> Result<(), String> {
        let (all, now) = (format!("{version}@100%"), "--durable-objects-code-update-mode");
        self.run(&["versions", "deploy", "--yes", "--name", NAME, "--message", message, now, "immediate", &all])?;
        match self.deployments()?.pop().as_deref() {
            Some([(alone, 100)]) if alone == version => Ok(()),
            other => Err(format!("Cloudflare says {other:?}")),
        }
    }

    fn try_out(&mut self, version: &str) -> Result<(), String> {
        let mut tail = Tail::start(self.command(&["tail", NAME, "--format", "json", "--version-id", version]))?;
        // Until it answers itself, and until what it does is seen: otherwise an error later on wouldn't be.
        let start = Instant::now();
        loop {
            let (status, by) = self.ask("/healthz", Some(version), None, false)?;
            if let Some(seen) = tail.next(version, Duration::from_secs(2))?
                && by == version
            {
                match seen.wrong {
                    None => break,
                    Some(wrong) => return Err(wrong),
                }
            }
            if start.elapsed() > SPREAD {
                return Err(format!("/healthz: {status} by version {by:?}, and `wrangler tail` showed nothing of it in {SPREAD:?}"));
            }
        }
        let token = self.token.as_deref();
        let asks =
            [("/healthz", None, false, 200), (INDEX, None, false, 401), ("/token", Some("junk"), true, 401), (INDEX, token, false, 200)];
        for (path, token, is_post, wanted) in asks.into_iter().take(if token.is_some() { 4 } else { 3 }) {
            let (status, _) = self.ask(path, Some(version), token, is_post)?;
            if status != wanted {
                return Err(format!("{path}: {status} and not {wanted}"));
            }
        }
        if token.is_none() {
            println!("{version}: asked for no package, as MUZTAZH_TOKEN isn't set");
        }
        self.tail = Some(tail);
        Ok(())
    }

    fn watch(&mut self, version: &str, enough: usize) -> Result<usize, String> {
        let tail = self.tail.as_mut().ok_or("nothing is watched")?;
        let (start, mut clients) = (Instant::now(), 0);
        while start.elapsed() < WATCH || clients < enough {
            if start.elapsed() > WAIT {
                return Err(format!("only {clients} requests of clients in {WAIT:?}"));
            }
            let Some(seen) = tail.next(version, Duration::from_secs(1))? else { continue };
            if let Some(wrong) = seen.wrong {
                return Err(wrong);
            }
            clients += usize::from(seen.is_client);
        }
        Ok(clients)
    }
}

/// `wrangler tail`, which runs until this is dropped.
struct Tail {
    child: Child,
    events: Receiver<Value>,
}

impl Tail {
    fn start(mut command: Command) -> Result<Tail, String> {
        let mut child = command.stdout(Stdio::piped()).spawn().map_err(|error| format!("wrangler: {error}"))?;
        let out = child.stdout.take().ok_or("wrangler tail: no output")?;
        let (sender, events) = channel();
        std::thread::spawn(move || {
            let all = serde_json::Deserializer::from_reader(BufReader::new(out)).into_iter::<Value>();
            all.map_while(Result::ok).all(|event| sender.send(event).is_ok())
        });
        Ok(Tail { child, events })
    }

    /// What this version did next, if that is soon.
    fn next(&mut self, version: &str, wait: Duration) -> Result<Option<Seen>, String> {
        match self.events.recv_timeout(wait) {
            Ok(event) => Ok(Seen::read(&event, version)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("wrangler tail ended, so nothing would be seen".to_owned()),
        }
    }
}

impl Drop for Tail {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn deployments(text: &str) -> Result<Vec<Vec<Share>>, String> {
    let cant = || format!("wrangler deployments list: {text}");
    let mut all: Vec<Value> = serde_json::from_str(text).map_err(|_| cant())?;
    all.sort_by_key(|one| one["created_on"].as_str().unwrap_or_default().to_owned());
    let share = |one: &Value| Some((one["version_id"].as_str()?.to_owned(), u8::try_from(one["percentage"].as_u64()?).ok()?));
    all.iter().map(|one| one["versions"].as_array()?.iter().map(share).collect()).collect::<Option<_>>().ok_or_else(cant)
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
        let text = r#"[{"id": "2", "versions": [{"version_id": "b", "percentage": 90}, {"version_id": "c", "percentage": 10}], "created_on": "2027-01-01T16:09:44.999039Z"},
            {"id": "1", "versions": [{"version_id": "a", "percentage": 100}], "created_on": "2027-01-01T15:03:33.676353Z"}]"#;
        let share = |version: &str, share| (version.to_owned(), share);
        assert_eq!(deployments(text).unwrap(), [vec![share("a", 100)], vec![share("b", 90), share("c", 10)]]);
        for wrong in
            ["", "{}", r#"[{"versions": [{"version_id": "a"}]}]"#, r#"[{"versions": [{"version_id": "a", "percentage": 12.5}]}]"#, "[{}]"]
        {
            deployments(wrong).unwrap_err();
        }
    }

    #[test]
    fn the_uploads_name_is_found() {
        let text = "{\"type\":\"wrangler-session\"}\n{\"type\":\"version-upload\",\"worker_name\":\"muztazh\",\"version_id\":\"a-b\"}\n";
        assert_eq!(uploaded(text).as_deref(), Some("a-b"));
        assert_eq!(uploaded("{\"type\":\"wrangler-session\"}\n"), None);
    }
}
