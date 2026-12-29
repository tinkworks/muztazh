//! Why a request has no file to answer with. `Clone`, because everyone who waited for one fetch gets its answer.

use std::fmt;

use hyper::StatusCode;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Fail {
    /// Upstream says there is no such file, or the path names nothing.
    Missing,
    /// Upstream couldn't be reached, answered with an error, or was cut off.
    Upstream(String),
    /// Upstream's file isn't the one its index promises. It isn't kept, and its end was sent to nobody.
    Mismatch(String),
    /// This server's own fault: its disk, mostly.
    Internal(String),
}

impl Fail {
    pub(crate) fn status(&self) -> StatusCode {
        match self {
            Fail::Missing => StatusCode::NOT_FOUND,
            Fail::Upstream(_) | Fail::Mismatch(_) => StatusCode::BAD_GATEWAY,
            Fail::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fail::Missing => f.write_str("not found"),
            Fail::Upstream(why) => write!(f, "upstream: {why}"),
            Fail::Mismatch(why) => write!(f, "refused: {why}"),
            Fail::Internal(why) => write!(f, "internal: {why}"),
        }
    }
}

impl From<std::io::Error> for Fail {
    fn from(error: std::io::Error) -> Fail {
        Fail::Internal(error.to_string())
    }
}
