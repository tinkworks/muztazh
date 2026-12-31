//! What a path names, in whichever format.

use crate::cargo;
use crate::download::{self, Host};
use crate::maven::{self, Repo};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    Cargo(cargo::Asked),
    Maven(maven::Asked),
    Download(download::Asked),
}

impl Asked {
    pub(crate) fn read(path: &str) -> Option<Asked> {
        let cargo = cargo::Asked::read(path).map(Asked::Cargo);
        let maven = || maven::Asked::read(path).map(Asked::Maven);
        cargo.or_else(maven).or_else(|| download::Asked::read(path).map(Asked::Download))
    }

    /// The path that names it, always the same one. It is also the name of its Durable Object.
    pub(crate) fn path(&self) -> String {
        match self {
            Asked::Cargo(asked) => asked.path(),
            Asked::Maven(asked) => asked.path(),
            Asked::Download(asked) => asked.path(),
        }
    }

    /// Which registry it is of, as the metrics call it.
    pub(crate) fn registry(&self) -> &'static str {
        match self {
            Asked::Cargo(_) => "crates",
            Asked::Maven(asked) => asked.repo.name(),
            Asked::Download(asked) => asked.host.name(),
        }
    }

    /// Whether it is a plain download from GitHub.
    pub(crate) fn is_on_github(&self) -> bool {
        matches!(self, Asked::Download(asked) if asked.host == Host::GitHub)
    }

    /// Whether it is checked once a day, and not when an index is.
    pub(crate) fn is_settled(&self) -> bool {
        matches!(self, Asked::Download(asked) if asked.is_of_a_version())
    }

    /// Whether what it names never changes.
    pub(crate) fn is_file(&self) -> bool {
        match self {
            Asked::Cargo(asked) => matches!(asked, cargo::Asked::File { .. }),
            Asked::Maven(asked) => asked.kind == maven::Kind::File,
            Asked::Download(asked) => asked.is_file(),
        }
    }
}

/// Where a path's content is, as a Durable Object says it: in a header, and in its notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Is {
    /// In R2.
    Here,
    /// Nowhere: its registry has no such file.
    Missing,
    /// At the same path of another repository.
    In(Repo),
}

impl Is {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Is::Here => "here",
            Is::Missing => "missing",
            Is::In(repo) => repo.name(),
        }
    }

    pub(crate) fn read(name: &str) -> Option<Is> {
        [Is::Here, Is::Missing].into_iter().chain(Repo::ALL.map(Is::In)).find(|is| is.name() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_something_is_has_a_name_of_its_own() {
        for is in [Is::Here, Is::Missing, Is::In(Repo::Central), Is::In(Repo::Google), Is::In(Repo::Plugins)] {
            assert_eq!(Is::read(is.name()), Some(is));
        }
        assert_eq!(Is::read(""), None);
    }
}
