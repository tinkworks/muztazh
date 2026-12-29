//! A file sent on while it is still arriving. A large one would otherwise keep a client waiting for its first byte
//! until it gives up.
//!
//! What is sent this way isn't checked yet, so the last piece is held back until it is: of a file that turns out wrong,
//! or is cut off, no client gets all, and each sees that from the length it was told. That holds only for who asked for
//! the whole file: a range could end before the last piece.

use std::io;
use std::path::PathBuf;

use bytes::Bytes;
use tokio::fs::File;
use tokio::io::AsyncReadExt as _;
use tokio::sync::watch;

/// How much is held back.
pub(crate) const LAST: u64 = 64 << 10;
const PIECE: usize = 64 << 10;

/// How far a file is.
#[derive(Clone, Copy, Default)]
pub(crate) struct Progress {
    /// Bytes that can be read from it.
    pub(crate) here: u64,
    /// All of it is, it was checked, and it is kept.
    pub(crate) kept: bool,
}

/// Where a file is arriving. Its sender is gone when it was kept, or won't be.
#[derive(Clone)]
pub(crate) struct Arrival {
    pub(crate) path: PathBuf,
    /// How long upstream says it will be.
    pub(crate) length: u64,
    pub(crate) progress: watch::Receiver<Progress>,
}

/// How a fetch says that its file is arriving.
pub(crate) type Tell = watch::Sender<Option<Arrival>>;

impl Arrival {
    pub(crate) fn goes_on(&self) -> bool {
        self.progress.has_changed().is_ok()
    }

    /// `None` when it has just ended, one way or the other.
    pub(crate) async fn open(self) -> io::Result<Option<Arriving>> {
        match File::open(&self.path).await {
            // The open file stays readable when it gets its name in the store, or is taken away.
            Ok(file) => Ok(Some(Arriving { file, sent: 0, length: self.length, progress: self.progress })),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

pub(crate) struct Arriving {
    file: File,
    sent: u64,
    pub(crate) length: u64,
    progress: watch::Receiver<Progress>,
}

impl Arriving {
    /// The next piece, `None` after the last, and an error if the file won't be kept.
    pub(crate) async fn next(&mut self) -> io::Result<Option<Bytes>> {
        loop {
            let progress = *self.progress.borrow_and_update();
            let until = if progress.kept { self.length } else { progress.here.min(self.length.saturating_sub(LAST)) };
            if self.sent < until {
                let mut piece = vec![0; usize::try_from(until - self.sent).unwrap_or(usize::MAX).min(PIECE)];
                let read = self.file.read(&mut piece).await?;
                if read == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                piece.truncate(read);
                self.sent += read as u64;
                return Ok(Some(Bytes::from(piece)));
            }
            if progress.kept {
                return Ok(None);
            }
            // The last word may have come just before the sender went.
            if self.progress.changed().await.is_err() && !self.progress.borrow().kept {
                return Err(io::Error::other("the file was cut off, or isn't what its registry published"));
            }
        }
    }
}
