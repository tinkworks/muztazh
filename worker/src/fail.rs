//! Why a request has no file to answer with. `Clone`, because everyone who waited for one fetch gets its answer.

use std::fmt;

use js_sys::Error;
use wasm_bindgen::{JsCast as _, JsValue};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Fail {
    /// Upstream says there is no such file, or the path names nothing.
    Missing,
    /// It is there, and isn't given out: too new, or something that changes. This is what the client is told.
    Refused(String),
    /// Upstream couldn't be reached, answered with an error, or sent what isn't the file. Nothing of it is kept.
    Upstream(String),
    /// muztazh's own fault, or Cloudflare's.
    Internal(String),
}

impl Fail {
    pub(crate) fn status(&self) -> u16 {
        match self {
            Fail::Missing => 404,
            Fail::Refused(_) => 403,
            Fail::Upstream(_) => 502,
            Fail::Internal(_) => 500,
        }
    }
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fail::Missing => f.write_str("not found"),
            Fail::Refused(why) => f.write_str(why),
            Fail::Upstream(why) => write!(f, "upstream: {why}"),
            Fail::Internal(why) => write!(f, "internal: {why}"),
        }
    }
}

impl From<JsValue> for Fail {
    fn from(error: JsValue) -> Fail {
        Fail::Internal(said(&error))
    }
}

/// What a JavaScript error says.
pub(crate) fn said(error: &JsValue) -> String {
    let text = error.dyn_ref::<Error>().map(|error| String::from(error.to_string()));
    text.or_else(|| error.as_string()).unwrap_or_else(|| format!("{error:?}"))
}
