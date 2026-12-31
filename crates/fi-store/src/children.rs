// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The children of a session: those that its calls started.

use std::{path::PathBuf, time::SystemTime};

use diesel::sql_types::{BigInt, Bool, Nullable, Text};
use fi_core::{Cost, Ended, Entry, Report};

use crate::{
    LOCK, Record, Session, Store, StoreError, catalog::since_1970, derived, locked, records,
    sqlite::unsigned,
};

/// A session that a call of another one started.
#[derive(Debug, diesel::QueryableByName)]
pub struct Child {
    /// Its number.
    #[diesel(sql_type = BigInt)]
    pub id: i64,
    /// The first line of what it was asked.
    #[diesel(sql_type = Text)]
    pub task: String,
    /// Its last entry that a report covers.
    #[diesel(sql_type = Nullable<BigInt>)]
    reported: Option<i64>,
    /// Whether it has an entry after that.
    #[diesel(sql_type = Bool)]
    moved: bool,
}

/// A session whose model waits for the result of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// Its last entry, which has the call.
    pub entry: i64,
    /// Its directory.
    pub cwd: PathBuf,
}

/// A session that a call of another one started, or a call of a session below that one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descendant {
    /// Its number.
    pub id: i64,
    /// How many calls lead to it, from one on.
    pub depth: usize,
    /// The first line of what it was asked.
    pub task: String,
    /// When it was made.
    pub started_at: SystemTime,
    /// When its last entry was stored.
    pub stored_at: SystemTime,
    /// How it ended. `None` while it is in use.
    pub ended: Option<Ended>,
    /// What it cost, with all below it.
    pub cost: Cost,
}

/// What a parent was not told yet of a child.
enum News {
    /// It is still in use.
    Working,
    Ended(Report),
}

impl Session {
    /// The children whose call is between the first entry of the session and its head, oldest
    /// first.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub fn children(&self) -> Result<Vec<Child>, StoreError> {
        self.journal.children()
    }
}

impl Store {
    /// As [`Session::children`], of session `id`, also while it is in use.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub fn children(&self, id: i64) -> Result<Vec<Child>, StoreError> {
        self.database.children(id)
    }

    /// Every session below session `id`, on all its branches, also while they are in use. Each one
    /// is followed by those below it, the oldest first.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub fn descendants(&self, id: i64) -> Result<Vec<Descendant>, StoreError> {
        let rows = self.database.descendants(id)?.into_iter();
        rows.map(|row| {
            let ended = match row.told {
                Some(ref told) => {
                    serde_json::from_str(told).map_err(|source| StoreError::List(source.into()))?
                }
                None if row.done => Ended::Done,
                None => Ended::Interrupted,
            };
            Ok(Descendant {
                id: row.id,
                depth: usize::try_from(row.depth).unwrap_or(usize::MAX),
                task: row.task,
                started_at: since_1970(unsigned(row.created_at)),
                stored_at: since_1970(unsigned(row.stored_at)),
                ended: (!self.is_used(row.id)?).then_some(ended),
                cost: self.cost(row.id)?,
            })
        })
        .collect()
    }

    /// The entries of session `id` from the one after `after`, or from its first, to its head, also
    /// while it is in use.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub fn log(&self, id: i64, after: Option<i64>) -> Result<Vec<Record>, StoreError> {
        records(self.database.history(id, after)?)
    }

    /// Session `id` as its own call sees it, while it is in use.
    ///
    /// # Errors
    ///
    /// When there is no such session, it has no entry, or it cannot be read.
    pub fn caller(&self, id: i64) -> Result<Caller, StoreError> {
        let (head, cwd) = self.database.caller(id)?;
        Ok(Caller {
            entry: head.ok_or(StoreError::NoSession(id))?,
            cwd: PathBuf::from(cwd),
        })
    }

    /// The reports to add to session `id`: one for each of its children that ended and did
    /// something since its last report, oldest child first. Both the call and that last report are
    /// looked for between the first entry of the session and its head, so each branch gets its own.
    ///
    /// All of it comes from what is stored, so an ending that only the process of the child knew is
    /// [`Ended::Interrupted`]. A child in use has not ended. The texts are whole.
    ///
    /// # Errors
    ///
    /// When the sessions cannot be read.
    pub fn owed(&self, id: i64) -> Result<Vec<Report>, StoreError> {
        let news = self.news(id)?.into_iter();
        Ok(news
            .filter_map(|news| match news {
                News::Working => None,
                News::Ended(report) => Some(report),
            })
            .collect())
    }

    /// What session `parent` was not told yet of `child`, as one of [`Self::owed`], for a caller that
    /// knows that it ended. Its lock is not asked: a program that starts at that moment has a copy of
    /// it for a while.
    ///
    /// # Errors
    ///
    /// When the sessions cannot be read.
    pub fn report(&self, parent: i64, child: i64) -> Result<Option<Report>, StoreError> {
        let mut children = self.database.children(parent)?.into_iter();
        let child = children.find(|one| one.id == child);
        child.map_or(Ok(None), |child| self.report_of(child))
    }

    /// Whether the call that started `child` is on another branch of `parent` than the current one.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub fn is_apart(&self, parent: i64, child: i64) -> Result<bool, StoreError> {
        self.database.is_apart(parent, child)
    }

    /// What session `id` was not told yet of its children.
    fn news(&self, id: i64) -> Result<Vec<News>, StoreError> {
        let mut news = Vec::new();
        for child in self.database.children(id)? {
            if child.moved {
                news.extend(self.news_of(child)?);
            }
        }
        Ok(news)
    }

    fn news_of(&self, child: Child) -> Result<Option<News>, StoreError> {
        // Before its entries, which are then all of those of a child that is not in use.
        let working = self.is_used(child.id)?;
        let report = self.report_of(child)?;
        Ok(report.map(|report| {
            if working {
                News::Working
            } else {
                News::Ended(report)
            }
        }))
    }

    /// Whether a process uses session `id`.
    fn is_used(&self, id: i64) -> Result<bool, StoreError> {
        let path = self.directory(id).join(LOCK);
        locked(&path).map_err(|source| StoreError::Lock { path, source })
    }

    /// The report of `child` if it ended now.
    fn report_of(&self, child: Child) -> Result<Option<Report>, StoreError> {
        let mut past = records(self.database.history(child.id, None)?)?;
        past.retain(|record| child.reported.is_none_or(|reported| record.id > reported));
        // An effort or a compaction is nothing a parent waits for.
        let last = past
            .iter()
            .rfind(|record| !matches!(record.entry, Entry::Effort(_) | Entry::Compaction(_)));
        let Some(last) = last else {
            return Ok(None);
        };
        // One that waits for its own children is not done, whatever its model said.
        let done = self.database.is_done(last.id)? && self.news(child.id)?.is_empty();
        let said = past.iter().rev().find_map(|record| match record.entry {
            Entry::Assistant { .. } => derived::searched(&record.entry),
            Entry::User(_)
            | Entry::Results(_)
            | Entry::Effort(_)
            | Entry::Compaction(_)
            | Entry::Report(_) => None,
        });
        Ok(Some(Report {
            session: child.id,
            entry: last.id,
            task: child.task,
            ended: if done {
                Ended::Done
            } else {
                Ended::Interrupted
            },
            text: said.unwrap_or_default(),
        }))
    }
}
