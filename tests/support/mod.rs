//! What every format's tests need: a fake registry that counts what it is asked, a running muztazh, and plain requests.

pub(crate) mod r2;
pub(crate) mod worker;
#[path = "crates.rs"]
pub(crate) mod world;

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Condvar, Mutex};

/// An empty directory of this test's own.
pub(crate) fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clear the last run's files");
    }
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mood {
    Well,
    /// Answers 503.
    Down,
    /// Closes the connection halfway through a file.
    CutsOff,
    /// Stops halfway through a file, until the mood changes to the one it goes on in.
    Pauses,
}

struct State {
    /// The content, and header lines of the file's own.
    files: HashMap<String, (Vec<u8>, String)>,
    asked: Vec<String>,
    mood: Mood,
    held: bool,
}

/// A registry on this machine. An `ETag` is the file's length and first bytes: enough to tell the tests' files apart.
#[derive(Clone)]
pub(crate) struct Registry {
    pub(crate) url: String,
    state: Arc<(Mutex<State>, Condvar)>,
}

impl Registry {
    pub(crate) fn start() -> Registry {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!("http://{}", listener.local_addr().expect("its address"));
        let state = State { files: HashMap::new(), asked: Vec::new(), mood: Mood::Well, held: false };
        let registry = Registry { url, state: Arc::new((Mutex::new(state), Condvar::new())) };
        let served = registry.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let served = served.clone();
                std::thread::spawn(move || served.serve(stream));
            }
        });
        registry
    }

    pub(crate) fn put(&self, path: &str, bytes: impl Into<Vec<u8>>) {
        self.put_with(path, bytes, "");
    }

    /// `headers` are whole lines, each with its line end. With a `location` the answer is a redirect. With `no-length` it
    /// doesn't say how long it is, and a `content-length` is said in place of the true one.
    pub(crate) fn put_with(&self, path: &str, bytes: impl Into<Vec<u8>>, headers: &str) {
        self.state.0.lock().unwrap().files.insert(path.to_owned(), (bytes.into(), headers.to_owned()));
    }

    pub(crate) fn remove(&self, path: &str) {
        self.state.0.lock().unwrap().files.remove(path);
    }

    pub(crate) fn mood(&self, mood: Mood) {
        self.state.0.lock().unwrap().mood = mood;
        self.state.1.notify_all();
    }

    /// Answers nothing until released.
    pub(crate) fn hold(&self, held: bool) {
        self.state.0.lock().unwrap().held = held;
        self.state.1.notify_all();
    }

    /// How often a path was asked for.
    pub(crate) fn asked(&self, path: &str) -> usize {
        self.state.0.lock().unwrap().asked.iter().filter(|p| *p == path).count()
    }

    /// How many requests came, for any path.
    pub(crate) fn asked_at_all(&self) -> usize {
        self.state.0.lock().unwrap().asked.len()
    }

    /// Waits until this many requests came, for any path.
    pub(crate) fn wait_for(&self, count: usize) {
        let limit = std::time::Duration::from_secs(20);
        let (state, late) = self.state.1.wait_timeout_while(self.state.0.lock().unwrap(), limit, |s| s.asked.len() < count).unwrap();
        assert!(!late.timed_out(), "{:?}", state.asked);
    }

    fn serve(&self, mut stream: TcpStream) {
        let Some((path, headers)) = head(&stream) else { return };
        let (found, mood) = {
            let mut state = self.state.0.lock().unwrap();
            state.asked.push(path.clone());
            self.state.1.notify_all();
            let state = self.state.1.wait_while(state, |s| s.held).unwrap();
            (state.files.get(&path).cloned(), state.mood)
        };
        let close = "connection: close\r\n";
        let _ = match found {
            _ if mood == Mood::Down => write!(stream, "HTTP/1.1 503 Down\r\n{close}content-length: 0\r\n\r\n"),
            None => write!(stream, "HTTP/1.1 404 No\r\n{close}content-length: 0\r\n\r\n"),
            Some((_, own)) if own.starts_with("location:") => {
                write!(stream, "HTTP/1.1 303 There\r\n{close}{own}content-length: 0\r\n\r\n")
            }
            Some((bytes, own)) => {
                let etag = format!("\"{}-{:?}\"", bytes.len(), bytes.iter().map(|b| u32::from(*b)).sum::<u32>());
                if headers.get("if-none-match") == Some(&etag) {
                    write!(stream, "HTTP/1.1 304 Same\r\n{close}etag: {etag}\r\n\r\n")
                } else {
                    let half = bytes.len() / 2;
                    let said = own.starts_with("no-length:") || own.starts_with("content-length:");
                    let length = if said { String::new() } else { format!("content-length: {}\r\n", bytes.len()) };
                    write!(stream, "HTTP/1.1 200 OK\r\n{close}{own}etag: {etag}\r\n{length}\r\n")
                        .and_then(|()| stream.write_all(&bytes[..half]))
                        .and_then(|()| {
                            let state = self.state.1.wait_while(self.state.0.lock().unwrap(), |s| s.mood == Mood::Pauses).unwrap();
                            let cut = [mood, state.mood].contains(&Mood::CutsOff);
                            drop(state);
                            if cut { Ok(()) } else { stream.write_all(&bytes[half..]) }
                        })
                }
            }
        };
    }
}

/// A request's path, or an answer's status, and the headers.
fn head(stream: &TcpStream) -> Option<(String, HashMap<String, String>)> {
    let mut lines = BufReader::new(stream.try_clone().ok()?).lines();
    let path = lines.next()?.ok()?.split(' ').nth(1)?.to_owned();
    let mut headers = HashMap::new();
    for line in lines.map_while(Result::ok).take_while(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':')?;
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    Some((path, headers))
}

/// The Worker, running.
pub(crate) struct Muztazh {
    pub(crate) child: Child,
    pub(crate) address: SocketAddr,
}

impl Drop for Muztazh {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Muztazh {
    pub(crate) fn get(&self, path: &str, headers: &[(&str, &str)]) -> Answer {
        self.ask("GET", path, headers)
    }

    pub(crate) fn ask(&self, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
        self.begin(method, path, headers).end()
    }

    pub(crate) fn post(&self, path: &str, headers: &[(&str, &str)], body: &str) -> Answer {
        let length = body.len().to_string();
        let mut begun = self.begin("POST", path, &[headers, &[("content-length", &length)]].concat());
        begun.stream.write_all(body.as_bytes()).expect("send");
        begun.end()
    }

    /// Asks, and leaves the answer to be read.
    pub(crate) fn begin(&self, method: &str, path: &str, headers: &[(&str, &str)]) -> Begun {
        let mut stream = TcpStream::connect(self.address).expect("connect");
        let mut request = format!("{method} {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n");
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        stream.write_all(format!("{request}\r\n").as_bytes()).expect("send");
        Begun { stream, all: Vec::new() }
    }
}

pub(crate) struct Begun {
    stream: TcpStream,
    all: Vec<u8>,
}

impl Begun {
    /// Waits for this many bytes, the head's among them.
    pub(crate) fn wait_for(&mut self, count: usize) {
        let mut some = vec![0; count];
        self.stream.read_exact(&mut some).expect("a part of the answer");
        self.all.extend(some);
    }

    /// Whether nothing comes for a moment.
    pub(crate) fn is_silent(&mut self) -> bool {
        self.stream.set_read_timeout(Some(std::time::Duration::from_millis(300))).expect("a limit");
        let silent = self.stream.peek(&mut [0]).is_err();
        self.stream.set_read_timeout(None).expect("no limit");
        silent
    }

    /// The rest, which may end early.
    pub(crate) fn end(mut self) -> Answer {
        let mut all = self.all;
        self.stream.read_to_end(&mut all).expect("read");
        let end = all.windows(4).position(|w| w == b"\r\n\r\n").expect("a head") + 4;
        let mut lines = std::str::from_utf8(&all[..end]).expect("text").lines();
        let status = lines.next().and_then(|l| l.split(' ').nth(1)).and_then(|s| s.parse().ok()).expect("a status");
        let headers = lines.filter_map(|l| l.split_once(':')).map(|(n, v)| (n.to_ascii_lowercase(), v.trim().to_owned())).collect();
        Answer { status, headers, body: all.split_off(end) }
    }
}

#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) body: Vec<u8>,
}

impl Answer {
    pub(crate) fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", String::as_str)
    }
}
