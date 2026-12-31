// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a way to run children has to do.

use std::{fmt, path::PathBuf, pin::Pin};

use fi_core::{Effort, Ended};
use fi_runtime::{Message, User};
use fi_store::StoreError;

/// The future of a trait that is used as `dyn`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A way to run children.
pub trait Agent: Send + Sync {
    /// Opens a child. A refusal leaves no session.
    fn open(&self, open: Open) -> BoxFuture<'_, Result<Opened, Refused>>;
}

/// An open child. Dropping it ends its shell, program or connection, and frees its session.
///
/// What it does is known only by what it stores: each step in its session, before the next one.
pub trait Child: Send {
    /// Its session in the store of fi.
    fn session(&self) -> i64;

    /// Works on `message` until nothing is left to do. For a child, the user is its parent.
    ///
    /// Its own children are part of its work: it is done once [`Queue::wait`] says so. A message of
    /// the queue is read as soon as the agent can take one, at the latest when its model is done.
    /// After a cancel it returns with nothing left running.
    ///
    /// [`Queue::wait`]: fi_runtime::Queue::wait
    fn work<'a>(&'a mut self, message: Message, user: User<'a>) -> BoxFuture<'a, Ended>;
}

/// Which child to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Open {
    /// One that is not there yet.
    New(New),
    /// The session with this number, which ended.
    Stored(i64),
}

/// What a new child is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct New {
    /// The session of its parent.
    pub parent: i64,
    /// The entry of the parent with the call that starts it.
    pub call: i64,
    /// Its directory, which is there.
    pub cwd: PathBuf,
    /// Its model, else that of its parent.
    pub model: Option<String>,
    /// Its effort, else that of its parent.
    pub effort: Option<Effort>,
}

/// A child that was opened.
pub struct Opened {
    /// The child.
    pub child: Box<dyn Child>,
    /// What its parent has to know of how it was opened, one line each.
    pub notes: Vec<String>,
}

impl fmt::Debug for Opened {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Opened")
            .field("session", &self.child.session())
            .field("notes", &self.notes)
            .finish()
    }
}

/// Why a child was not opened, or not asked: the model of the parent reads it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Refused(pub String);

impl From<StoreError> for Refused {
    fn from(error: StoreError) -> Self {
        Self(format!("cannot read the sessions: {error}"))
    }
}
