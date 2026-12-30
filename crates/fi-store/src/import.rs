// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The sessions of another agent. Each one is stored in one transaction, and its rows are given
//! one at a time, so that it is never whole in memory.

use std::{fs, time::SystemTime};

use fi_core::Foreign;

use crate::{Places, Store, StoreError, lock};

/// A session of another agent.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    /// The agent.
    pub origin: &'a str,
    /// The id that the agent gives the session.
    pub id: &'a str,
    /// Its working directory.
    pub cwd: &'a str,
    /// When it was started.
    pub created_at: SystemTime,
    /// What names its project.
    pub places: &'a Places,
}

/// What the rows of a session say of it as a whole.
#[derive(Clone, Copy, Debug)]
pub struct Ending {
    /// The entry that the agent would go on from, by its number among those given.
    pub head: Option<usize>,
    /// The last time of the rows.
    pub latest: Option<SystemTime>,
}

/// Where the rows of a session are given, in the order to store them.
pub type Emit<'a> = &'a mut dyn FnMut(Foreign) -> Result<(), StoreError>;

/// What became of a session that was imported, with its number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Imported {
    /// It was not stored.
    Added(i64),
    /// It was stored, and fi had not continued it: its rows are those of this time.
    Replaced(i64),
    /// Nothing was added to it since it was stored.
    Unchanged(i64),
    /// Something was added to it, but fi continued it: it stays as it is.
    Kept(i64),
}

impl Store {
    /// Stores the session `source`, whose rows `read` gives. It may read them twice, the first
    /// time to tell whether anything is new.
    ///
    /// # Errors
    ///
    /// When `read` fails, another process uses the session, or it cannot be stored. Nothing is
    /// stored of it then.
    pub fn import<E: From<StoreError>>(
        &self,
        source: &Source<'_>,
        mut read: impl FnMut(Emit<'_>) -> Result<Ending, E>,
    ) -> Result<Imported, E> {
        loop {
            if let Some(known) = self.database.imported(source.origin, source.id)? {
                // A first reading says whether anything is new, and takes no lock.
                let latest: Option<SystemTime> = read(&mut |_| Ok(()))?.latest;
                let added = match latest {
                    Some(latest) => !self.database.seen(known.number, latest)?,
                    None => false,
                };
                if !added {
                    return Ok(Imported::Unchanged(known.number));
                }
                if known.continued {
                    return Ok(Imported::Kept(known.number));
                }
                let (_lock, stored) = self.claim(known.number)?;
                if !stored {
                    return Err(StoreError::NoSession(known.number).into());
                }
                return Ok(if self.database.replace(known.number, source, &mut read)? {
                    Imported::Replaced(known.number)
                } else {
                    Imported::Kept(known.number)
                });
            }
            let (number, directory) = self.reserve()?;
            let _lock = lock(number, &directory)?;
            let added: Result<bool, E> = self.database.add(number, source, &mut read);
            if !matches!(added, Ok(true)) {
                // What went wrong says more than a directory that stays.
                drop(fs::remove_dir_all(&directory));
            }
            // Else another process stored it meanwhile: it is there now.
            if added? {
                return Ok(Imported::Added(number));
            }
        }
    }

    /// Records that the session `child` of `origin` started from the session `parent`, when both
    /// are stored and `child` has no parent yet.
    ///
    /// # Errors
    ///
    /// When it cannot be stored.
    pub fn link(&self, origin: &str, child: &str, parent: &str) -> Result<(), StoreError> {
        self.database.link(origin, child, parent)
    }
}
