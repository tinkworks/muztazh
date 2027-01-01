//! R2, as far as the Worker uses it: `head`, `get`, `put` and `delete` as Cloudflare's runtime asks for them, in memory. A `put` is
//! kept only if it is whole and fits the checksum that came with it, as R2 does it.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};

use md5::Md5;
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha512};

#[derive(Default)]
struct State {
    /// The content, and the notes that were put with it.
    objects: HashMap<String, (Vec<u8>, Value)>,
    down: bool,
    held: bool,
    /// How many of the next `head`s get no answer, ever.
    lost: usize,
    /// The one object that every request for gets an error.
    broken: Option<String>,
}

#[derive(Clone)]
pub(crate) struct R2 {
    pub(crate) address: SocketAddr,
    state: Arc<(Mutex<State>, Condvar)>,
}

impl R2 {
    pub(crate) fn start() -> R2 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let r2 = R2 { address: listener.local_addr().expect("its address"), state: Arc::default() };
        let served = r2.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let served = served.clone();
                // One that is cut off has nobody to tell.
                std::thread::spawn(move || served.serve(stream));
            }
        });
        r2
    }

    pub(crate) fn put(&self, key: &str, bytes: impl Into<Vec<u8>>) {
        self.state.0.lock().unwrap().objects.insert(key.to_owned(), (bytes.into(), json!([])));
    }

    pub(crate) fn take(&self, key: &str) {
        assert!(self.state.0.lock().unwrap().objects.remove(key).is_some(), "there is no {key}");
    }

    /// Keeps an object without one of the notes that were put with it.
    pub(crate) fn forget(&self, key: &str, note: &str) {
        let mut state = self.state.0.lock().unwrap();
        let notes = state.objects.get_mut(key).and_then(|(_, notes)| notes.as_array_mut()).expect("an object with notes");
        let before = notes.len();
        notes.retain(|one| one["k"] != note);
        assert_eq!(notes.len() + 1, before, "it has no {note}: {notes:?}");
    }

    /// What is kept below a prefix.
    pub(crate) fn keys(&self, prefix: &str) -> Vec<String> {
        let mut keys: Vec<_> = self.state.0.lock().unwrap().objects.keys().filter(|key| key.starts_with(prefix)).cloned().collect();
        keys.sort();
        keys
    }

    /// Answers every request with an error.
    pub(crate) fn down(&self, down: bool) {
        self.state.0.lock().unwrap().down = down;
    }

    /// Answers requests for this one with an error.
    pub(crate) fn break_one(&self, key: &str) {
        self.state.0.lock().unwrap().broken = Some(key.to_owned());
    }

    /// Answers nothing until released.
    pub(crate) fn hold(&self, held: bool) {
        self.state.0.lock().unwrap().held = held;
        self.state.1.notify_all();
    }

    /// Never answers the next `head`.
    pub(crate) fn lose_a_head(&self) {
        self.state.0.lock().unwrap().lost = 1;
    }

    pub(crate) fn lost_it(&self) -> bool {
        self.state.0.lock().unwrap().lost == 0
    }

    fn serve(&self, mut stream: TcpStream) -> Option<()> {
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut headers = HashMap::new();
        for line in reader.by_ref().lines().skip(1).map_while(Result::ok).take_while(|line| !line.is_empty()) {
            let (name, value) = line.split_once(':')?;
            headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
        }
        // `head` and `get` come in a header, `put` in front of the content.
        let (asked, content): (Value, _) = if let Some(asked) = headers.get("cf-r2-request") {
            (serde_json::from_str(asked).ok()?, Vec::new())
        } else {
            let number = |name: &str| headers.get(name).and_then(|number| number.parse::<usize>().ok());
            let mut all = vec![0; number("content-length")?];
            reader.read_exact(&mut all).ok()?;
            let content = all.split_off(number("cf-r2-metadata-size")?);
            (serde_json::from_slice(&all).ok()?, content)
        };
        let mut state = self.state.1.wait_while(self.state.0.lock().unwrap(), |state| state.held).unwrap();
        let (method, key) = (asked["method"].as_str()?, asked["object"].as_str()?);
        if method == "head" && state.lost > 0 {
            state.lost -= 1;
            drop(state);
            // Until the Worker gives up on it.
            let _ = stream.read(&mut [0]);
            return None;
        }
        let error = |status: u16, code: u16, why: &str| {
            let error = json!({ "version": 1, "v4code": code, "message": why });
            format!("HTTP/1.1 {status} No\r\nconnection: close\r\ncf-r2-error: {error}\r\ncontent-length: 0\r\n\r\n")
        };
        if state.down || state.broken.as_deref() == Some(key) {
            return stream.write_all(error(500, 10001, "We encountered an internal error. Please try again.").as_bytes()).ok();
        }
        if method == "put" {
            let sums = [
                // The one that `workerd` sends like this.
                ("md5", base64(&Md5::digest(&content))),
                ("sha1", format!("{:x}", Sha1::digest(&content))),
                ("sha256", format!("{:x}", Sha256::digest(&content))),
                ("sha512", format!("{:x}", Sha512::digest(&content))),
            ];
            if sums.iter().any(|(name, sum)| asked[name].as_str().is_some_and(|given| given != sum)) {
                let why = "The checksum you specified did not match what we received.";
                return stream.write_all(error(400, 10037, why).as_bytes()).ok();
            }
            state.objects.insert(key.to_owned(), (content, asked["customFields"].clone()));
        }
        if method == "delete" {
            state.objects.remove(key);
            return stream.write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 0\r\n\r\n").ok();
        }
        let Some((content, notes)) = state.objects.get(key) else {
            return stream.write_all(error(404, 10007, "The specified key does not exist.").as_bytes()).ok();
        };
        let sum = format!("{:x}", Sha256::digest(content));
        let (etag, notes) = (&sum[..32], if notes.is_array() { notes.clone() } else { json!([]) });
        let about = json!({
            "name": key, "version": etag, "size": content.len(), "etag": etag, "uploaded": 0, "httpFields": {}, "customFields": notes, "checksums": {},
        });
        let about = about.to_string();
        let content = if method == "get" { content.as_slice() } else { &[] };
        let (length, size) = (about.len() + content.len(), about.len());
        let head = format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncf-r2-metadata-size: {size}\r\ncontent-length: {length}\r\n\r\n");
        let all = [head.as_bytes(), about.as_bytes(), content].concat();
        // Others needn't wait until all of it is sent.
        drop(state);
        stream.write_all(&all).ok()
    }
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let of = |three: &[u8]| {
        let bits = (0..3).fold(0, |bits, at| (bits << 8) | u32::from(three.get(at).copied().unwrap_or(0)));
        (0..4).map(|at| if at > three.len() { '=' } else { char::from(DIGITS[(bits >> (18 - 6 * at)) as usize & 63]) }).collect::<String>()
    };
    bytes.chunks(3).map(of).collect()
}
