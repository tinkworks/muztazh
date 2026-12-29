//! Leaving an upstream that just failed alone for a while: a build asks for hundreds of files, and would wait for each.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const REST: u64 = 30;
/// The longest an answer that can change is waited for when there is a copy to answer with, and when there is none.
/// cargo and Gradle give up after 30 s.
const WAIT_WITH_COPY: Duration = Duration::from_secs(5);
const WAIT: Duration = Duration::from_secs(25);
/// The longest a package file may take: one that trickles in must not hold up all who ask for it for ever.
pub(crate) const WAIT_FILE: Duration = Duration::from_secs(600);

/// Seconds since 1970.
pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub(crate) fn wait(with_copy: bool) -> Duration {
    if with_copy { WAIT_WITH_COPY } else { WAIT }
}

/// Until when an upstream isn't asked about what is already here.
#[derive(Default)]
pub(crate) struct Rest(AtomicU64);

impl Rest {
    pub(crate) fn on(&self) -> bool {
        now() < self.0.load(Ordering::Relaxed)
    }

    pub(crate) fn begin(&self) {
        self.0.store(now() + REST, Ordering::Relaxed);
    }
}
