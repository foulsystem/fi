// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Projects and commits, as plain values: the store never runs git.

use std::{
    fmt,
    str::FromStr,
    sync::{Arc, Mutex, PoisonError},
};

use crate::{Session, Store, StoreError};

/// A project: the repository or directory that sessions are of.
#[derive(Debug, Eq, PartialEq)]
pub struct Project {
    /// Its number.
    pub id: i64,
    /// What it is called.
    pub name: String,
    /// The directories that are places of it.
    pub paths: Vec<String>,
    /// The `origin` remotes that are places of it.
    pub remotes: Vec<String>,
    /// Its tags, by kind then value.
    pub tags: Vec<(TagKind, String)>,
    /// How many sessions it has.
    pub sessions: i64,
    /// When it was used last, as `2026-01-31 23:59` in the local time zone.
    pub last_used: String,
}

/// What a tag of a project says about it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TagKind {
    /// A programming language.
    Language,
    /// What it is about.
    Domain,
    /// What it is built with.
    Technology,
}

impl fmt::Display for TagKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match *self {
            Self::Language => "language",
            Self::Domain => "domain",
            Self::Technology => "technology",
        })
    }
}

/// A text that names no [`TagKind`].
#[derive(Debug, thiserror::Error)]
#[error("the kind of a tag is language, domain or technology")]
pub struct UnknownTagKind;

impl FromStr for TagKind {
    type Err = UnknownTagKind;

    fn from_str(kind: &str) -> Result<Self, UnknownTagKind> {
        match kind {
            "language" => Ok(Self::Language),
            "domain" => Ok(Self::Domain),
            "technology" => Ok(Self::Technology),
            _ => Err(UnknownTagKind),
        }
    }
}

impl Store {
    /// Every project, by number.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub fn projects(&self) -> Result<Vec<Project>, StoreError> {
        self.database.projects()
    }

    /// Moves all of project `from` into project `into`, which keeps its name.
    ///
    /// # Errors
    ///
    /// When they are the same, either does not exist, or it cannot be stored.
    pub fn merge_projects(&self, from: i64, into: i64) -> Result<(), StoreError> {
        if from == into {
            return Err(StoreError::MergeSelf(from));
        }
        self.database.merge_projects(from, into)
    }

    /// Adds a tag to `project`, unless it has it.
    ///
    /// # Errors
    ///
    /// When there is no such project, or it cannot be stored.
    pub fn tag(&self, project: i64, kind: TagKind, value: &str) -> Result<(), StoreError> {
        self.database.tag(project, kind, value)
    }

    /// Removes a tag from `project`, if it has it.
    ///
    /// # Errors
    ///
    /// When there is no such project, or it cannot be stored.
    pub fn untag(&self, project: i64, kind: TagKind, value: &str) -> Result<(), StoreError> {
        self.database.untag(project, kind, value)
    }
}

/// What tells which project a new session is of, besides its working directory.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Places {
    /// The main directory of its git repository, which every worktree shares. Without one, the
    /// project is that of the working directory.
    pub directory: Option<String>,
    /// The `origin` remote, as `host/owner/repo`.
    pub remote: Option<String>,
}

/// What a working directory has checked out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Commit {
    /// The hash of the commit.
    pub hash: String,
    /// The first line of its message.
    pub subject: String,
    /// The branch, unless the head is detached.
    pub branch: Option<String>,
    /// Whether tracked files differ from the commit.
    pub dirty: bool,
}

/// What is checked out now. A session stores it with each entry, and who watches the working
/// directory sets it: clones share it.
#[derive(Clone, Debug, Default)]
pub struct Checkout(Arc<Mutex<Option<Commit>>>);

impl Checkout {
    /// Replaces what is checked out. `None` when it is not known.
    pub fn set(&self, commit: Option<Commit>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = commit;
    }

    /// What was set last.
    #[must_use]
    pub fn current(&self) -> Option<Commit> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Session {
    /// What the entries of this session are stored with, to be set by who watches its working
    /// directory.
    #[must_use]
    pub fn checkout(&self) -> Checkout {
        self.checkout.clone()
    }

    /// Whether the project of the session has a language tag.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub fn has_language(&self) -> Result<bool, StoreError> {
        self.journal.has_language()
    }

    /// Adds language tags to the project of the session.
    ///
    /// # Errors
    ///
    /// When they cannot be stored.
    pub fn add_languages(&mut self, languages: &[&str]) -> Result<(), StoreError> {
        self.journal.add_languages(languages)
    }
}
