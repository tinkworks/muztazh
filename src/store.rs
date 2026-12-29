//! The files on disk. A blob is named by its SHA-256 and appears under that name only when all of it is written,
//! hashed and synced: what is there is whole. A record says which blob is a URL's content now, and when that was checked.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::fs::File;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::watch;

use crate::arrival::{Arrival, Progress};
use crate::fail::Fail;

pub(crate) struct Store {
    dir: PathBuf,
    next: AtomicU64,
    /// Held while this process runs: a second one would clear the first's unfinished files.
    _lock: std::fs::File,
}

/// What a URL held when it was last asked for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub(crate) sha256: String,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
    /// Seconds since 1970 when upstream last said this is current.
    pub(crate) checked: u64,
}

/// A file being written. Dropped before [`Store::keep`], it leaves nothing.
pub(crate) struct Incoming {
    file: File,
    path: PathBuf,
    hash: Sha256,
    kept: bool,
    /// For those the file is sent on to while it arrives. Dropped without a last word when it isn't kept.
    progress: Option<watch::Sender<Progress>>,
    written: u64,
    told: Instant,
}

/// Others hear of what was written after this many bytes, or this long.
const TELL_BYTES: u64 = 256 << 10;
const TELL_AFTER: Duration = Duration::from_secs(1);

impl Drop for Incoming {
    fn drop(&mut self) {
        if !self.kept {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Incoming {
    pub(crate) async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.hash.update(bytes);
        self.file.write_all(bytes).await?;
        self.written += bytes.len() as u64;
        if let Some(progress) = &self.progress
            && (self.written - progress.borrow().here >= TELL_BYTES || self.told.elapsed() >= TELL_AFTER)
        {
            // Before that, it may not be in the file yet.
            self.file.flush().await?;
            self.told = Instant::now();
            progress.send_replace(Progress { here: self.written, kept: false });
        }
        Ok(())
    }

    /// Lets others read it while it is written, `length` bytes in the end.
    pub(crate) fn arrival(&mut self, length: u64) -> Arrival {
        let (sender, progress) = watch::channel(Progress::default());
        self.progress = Some(sender);
        Arrival { path: self.path.clone(), length, progress }
    }

    /// All that was written, to check it before it is kept.
    pub(crate) async fn read(&mut self) -> io::Result<Vec<u8>> {
        self.file.flush().await?;
        tokio::fs::read(&self.path).await
    }

    /// Another hash of all that was written, for a registry that publishes no SHA-256.
    pub(crate) async fn digest<D: Digest + Send + 'static>(&mut self) -> io::Result<String> {
        self.file.flush().await?;
        digest::<D>(File::open(&self.path).await?).await
    }
}

/// Whether `text` is a SHA-256 as this program writes it. A blob's name always is: it becomes a path.
pub(crate) fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut text, b| {
        let _ = write!(text, "{b:02x}");
        text
    })
}

pub(crate) async fn digest<D: Digest + Send + 'static>(mut file: File) -> io::Result<String> {
    use tokio::io::AsyncReadExt as _;
    let (mut hash, mut piece) = (D::new(), vec![0; 256 << 10]);
    loop {
        let read = file.read(&mut piece).await?;
        if read == 0 {
            return Ok(hex(&hash.finalize()));
        }
        hash.update(&piece[..read]);
    }
}

impl Store {
    pub(crate) fn open(dir: &Path) -> io::Result<Store> {
        std::fs::create_dir_all(dir)?;
        let lock = std::fs::File::create(dir.join("lock"))?;
        lock.try_lock().map_err(|_| io::Error::other("another muztazh uses this directory"))?;
        for part in ["blobs", "records", "incoming"] {
            std::fs::create_dir_all(dir.join(part))?;
        }
        // What a crash left half written.
        for left in std::fs::read_dir(dir.join("incoming"))? {
            std::fs::remove_file(left?.path())?;
        }
        Ok(Store { dir: dir.to_owned(), next: AtomicU64::new(0), _lock: lock })
    }

    fn blob_path(&self, sha256: &str) -> PathBuf {
        self.dir.join("blobs").join(sha256.get(..2).unwrap_or("xx")).join(sha256)
    }

    /// The blob and its length, if it is here.
    pub(crate) async fn blob(&self, sha256: &str) -> io::Result<Option<(File, u64)>> {
        // From a broken record, perhaps.
        if !is_sha256(sha256) {
            return Ok(None);
        }
        match File::open(self.blob_path(sha256)).await {
            Ok(file) => {
                let length = file.metadata().await?.len();
                Ok(Some((file, length)))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// A small blob's content. One that the disk damaged is taken away: it isn't here, and is fetched again.
    pub(crate) async fn read(&self, sha256: &str) -> io::Result<Option<Vec<u8>>> {
        use tokio::io::AsyncReadExt as _;
        let Some((mut file, _)) = self.blob(sha256).await? else { return Ok(None) };
        let mut content = Vec::new();
        file.read_to_end(&mut content).await?;
        if hex(&Sha256::digest(&content)) == sha256 {
            return Ok(Some(content));
        }
        eprintln!("muztazh: {sha256} is damaged");
        match tokio::fs::remove_file(self.blob_path(sha256)).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(None),
        }
    }

    pub(crate) async fn incoming(&self) -> io::Result<Incoming> {
        let path = self.dir.join("incoming").join(self.next.fetch_add(1, Ordering::Relaxed).to_string());
        // Made in one go: who stops waiting for it drops the whole, and the file goes with it.
        let make = move || {
            let file = File::from_std(std::fs::File::create_new(&path)?);
            Ok(Incoming { file, path, hash: Sha256::new(), kept: false, progress: None, written: 0, told: Instant::now() })
        };
        tokio::task::spawn_blocking(make).await.map_err(io::Error::other)?
    }

    /// Makes a finished file a blob, if its hash is `expected` when there is one. Returns its SHA-256.
    pub(crate) async fn keep(&self, mut incoming: Incoming, expected: Option<&str>) -> Result<String, Fail> {
        let sha256 = hex(&std::mem::take(&mut incoming.hash).finalize());
        if let Some(expected) = expected
            && expected != sha256
        {
            return Err(Fail::Mismatch(format!("its SHA-256 is {sha256}, and the index says {expected}")));
        }
        incoming.file.flush().await?;
        // Before the name, or a power cut could leave the name with less than the content. The name itself may be lost
        // with the power: then the file is fetched again.
        incoming.file.sync_all().await?;
        let path = self.blob_path(&sha256);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::rename(&incoming.path, &path).await?;
        incoming.kept = true;
        if let Some(progress) = &incoming.progress {
            progress.send_replace(Progress { here: incoming.written, kept: true });
        }
        Ok(sha256)
    }

    /// `key` is a path a format made from checked parts: `cargo/se/rd/serde`.
    fn record_path(&self, key: &str) -> PathBuf {
        self.dir.join("records").join(format!("{key}.json"))
    }

    /// The record, if there is one that can be read: a broken one is fetched again.
    pub(crate) async fn record<R: DeserializeOwned>(&self, key: &str) -> io::Result<Option<R>> {
        match tokio::fs::read(self.record_path(key)).await {
            Ok(text) => Ok(serde_json::from_slice(&text).ok()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn set_record<R: Serialize>(&self, key: &str, record: &R) -> io::Result<()> {
        let path = self.record_path(key);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut incoming = self.incoming().await?;
        incoming.write(&serde_json::to_vec(record)?).await?;
        incoming.file.flush().await?;
        incoming.file.sync_all().await?;
        tokio::fs::rename(&incoming.path, &path).await?;
        incoming.kept = true;
        Ok(())
    }
}
