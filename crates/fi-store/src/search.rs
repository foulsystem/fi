// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The search of all sessions, by what the user or the model wrote.

use serde::Serialize;

use crate::{Store, StoreError};

/// What is searched for.
#[derive(Clone, Copy, Debug)]
pub struct Search<'a> {
    /// The words, each of which an entry holds. Words between quotes are a phrase.
    pub words: &'a str,
    /// The number of the only project searched.
    pub project: Option<i64>,
    /// The first day searched, as `2026-01-31`.
    pub since: Option<&'a str>,
    /// The most sessions given.
    pub limit: u32,
}

/// The best entry of a session that holds the words.
#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Hit {
    /// The number of the session.
    pub session: i64,
    /// The number of the entry.
    pub entry: i64,
    /// The day of the entry, as `2026-01-31` in the local time zone.
    pub date: String,
    /// The name of the project of the session.
    pub project: String,
    /// The title of the session.
    pub title: Option<String>,
    /// The words around the ones found, on one line.
    pub excerpt: String,
}

impl Store {
    /// The sessions that hold the words of `search`, the best first.
    ///
    /// # Errors
    ///
    /// When there is no such project, `since` is not a date, or they cannot be searched.
    pub fn search(&self, search: &Search<'_>) -> Result<Vec<Hit>, StoreError> {
        match matching(search.words) {
            Some(query) => self.database.search(&query, search),
            None => Ok(Vec::new()),
        }
    }

    /// The number of the session of entry `entry`.
    ///
    /// # Errors
    ///
    /// When no session has such an entry.
    pub fn session_of(&self, entry: i64) -> Result<i64, StoreError> {
        self.database.session_of(entry)
    }
}

/// The query of FTS5 for `words`: each word, and each phrase between quotes, is a string, so
/// that nothing in them is syntax. `None` when nothing in them can be found.
fn matching(words: &str) -> Option<String> {
    // FTS5 would take a NUL for the end of the query.
    let words: String = words
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let mut terms: Vec<String> = Vec::new();
    // Every other part is between quotes, the last one too when its quote is not closed.
    for (index, part) in words.split('"').enumerate() {
        if index % 2 == 1 {
            terms.push(part.to_owned());
        } else {
            terms.extend(part.split_whitespace().map(str::to_owned));
        }
    }
    // A string without a word finds nothing, and so would the whole query.
    terms.retain(|term| term.chars().any(char::is_alphanumeric));
    let quoted: Vec<String> = terms.iter().map(|term| format!("\"{term}\"")).collect();
    (!quoted.is_empty()).then(|| quoted.join(" "))
}
