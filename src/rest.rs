//! Leaving an upstream that just failed alone for a while: a build asks for hundreds of files, and would wait for each.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::timeout;

use crate::fail::Fail;

/// Seconds without asking an upstream that just failed about what is already here.
const REST: u64 = 30;
/// The longest a fetch is waited for when there is a copy to answer with. The fetch goes on, for who asks next.
const WAIT_WITH_COPY: Duration = Duration::from_secs(5);
/// The longest a fetch may take of an index or list of versions, and of a package file: one that trickles in must not
/// hold up all who ask for it for ever. A large file is sent on while it arrives, so it may take long.
pub(crate) const WAIT_INDEX: Duration = Duration::from_secs(120);
pub(crate) const WAIT_FILE: Duration = Duration::from_secs(3600);

/// Seconds since 1970.
pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Until when one upstream isn't asked about what is already here.
#[derive(Default)]
pub(crate) struct Rest(AtomicU64);

impl Rest {
    pub(crate) fn begin(&self) {
        self.0.store(now() + REST, Ordering::Relaxed);
    }

    /// The answer of `fetch`, or `None` when the copy here has to do: upstream rests, fails or is slow.
    /// `fetch` has to be a flight, which goes on when nobody waits for it.
    pub(crate) async fn unless<T>(&self, what: &str, fetch: impl Future<Output = Result<T, Fail>>) -> Option<Result<T, Fail>> {
        if now() < self.0.load(Ordering::Relaxed) {
            return None;
        }
        match timeout(WAIT_WITH_COPY, fetch).await {
            Ok(Err(Fail::Upstream(_) | Fail::Internal(_))) => None,
            Ok(answer) => Some(answer),
            Err(_) => {
                eprintln!("muztazh: {what}: no answer in {} s, so the copy here is used", WAIT_WITH_COPY.as_secs());
                self.begin();
                None
            }
        }
    }
}
