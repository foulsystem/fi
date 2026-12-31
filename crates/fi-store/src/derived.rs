// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What is computed from an entry and stored beside it: its estimated size, its text for the
//! search, and the title of its session.

use diesel::{
    QueryResult, RunQueryDsl as _, SqliteConnection, sql_query,
    sql_types::{BigInt, Nullable, Text},
};
use fi_core::{Compaction, Content, Entry, Part};

/// The way of estimating that `estimate` follows, as `entry.estimator` says it.
const ESTIMATOR: i64 = 1;
/// The most characters of a title.
const TITLE: usize = 80;

/// Stores what is computed from entry `id` of session `session`. Raw SQL, since `v3` calls it on
/// the tables of its own version.
pub(crate) fn store(
    connection: &mut SqliteConnection,
    session: i64,
    id: i64,
    entry: &Entry,
) -> QueryResult<()> {
    if let Some(estimate) = estimate(entry) {
        sql_query("update entry set estimated_message_tokens = ?, estimator = ? where id = ?")
            .bind::<BigInt, _>(estimate)
            .bind::<BigInt, _>(ESTIMATOR)
            .bind::<BigInt, _>(id)
            .execute(connection)?;
    }
    if let Some(text) = searched(entry) {
        sql_query("insert into search (rowid, text) values (?, ?)")
            .bind::<BigInt, _>(id)
            .bind::<Text, _>(text)
            .execute(connection)?;
    }
    if let Some(title) = title(entry) {
        // The first one stays.
        sql_query("update session set title = coalesce(title, ?) where id = ?")
            .bind::<Nullable<Text>, _>(Some(title))
            .bind::<BigInt, _>(session)
            .execute(connection)?;
    }
    Ok(())
}

/// The title a session gets from `entry`, when it is a message of the user and none before it had
/// one: its first line that is not blank.
fn title(entry: &Entry) -> Option<String> {
    let Entry::User(ref content) = *entry else {
        return None;
    };
    first_text(content)?.lines().find_map(|line| {
        let printable: String = line
            .chars()
            .filter(|character| !character.is_control())
            .collect();
        let title: String = printable.trim().chars().take(TITLE).collect();
        (!title.is_empty()).then(|| title.trim_end().to_owned())
    })
}

/// What the search finds `entry` by: what the user or the model wrote.
pub(crate) fn searched(entry: &Entry) -> Option<String> {
    let text: String = match *entry {
        Entry::User(ref content) => first_text(content)?.to_owned(),
        Entry::Assistant { ref parts, .. } => parts
            .iter()
            .filter_map(|part| match *part {
                Part::Text(ref text) => Some(text.as_str()),
                Part::Call(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        // The child of a report is found by what it wrote.
        Entry::Results(_) | Entry::Effort(_) | Entry::Compaction(_) | Entry::Report(_) => {
            return None;
        }
    };
    (!text.is_empty()).then_some(text)
}

fn first_text(content: &[Content]) -> Option<&str> {
    content.iter().find_map(|content| match *content {
        Content::Text(ref text) => Some(text.as_str()),
        Content::Media { .. } => None,
    })
}

/// About how many tokens the model reads for `entry`: one for 2.24 bytes. `None` when that cannot
/// be told from its bytes.
fn estimate(entry: &Entry) -> Option<i64> {
    let bytes: usize = match *entry {
        Entry::User(ref content) => text_bytes(content)?,
        Entry::Assistant { ref parts, .. } => parts
            .iter()
            .map(|part| match *part {
                Part::Text(ref text) => text.len(),
                Part::Call(ref call) => call.name.len().saturating_add(call.input.get().len()),
            })
            .sum(),
        Entry::Results(ref results) => results
            .iter()
            .map(|result| text_bytes(&result.content))
            .sum::<Option<usize>>()?,
        Entry::Compaction(Compaction::View(ref view)) => view.len(),
        Entry::Compaction(Compaction::Native { ref native, .. }) => native.get().len(),
        Entry::Report(ref report) => report.to_string().len(),
        Entry::Effort(_) => return None,
    };
    i64::try_from(estimated_tokens(bytes)).ok()
}

/// About how many tokens a model reads in `bytes` of text: one for 2.24.
#[must_use]
pub fn estimated_tokens(bytes: usize) -> u64 {
    // 2.24 is 56 / 25.
    u64::try_from(bytes.saturating_mul(25).div_ceil(56)).unwrap_or(u64::MAX)
}

/// The bytes of `content`, or `None` with a media in it.
fn text_bytes(content: &[Content]) -> Option<usize> {
    content
        .iter()
        .map(|content| match *content {
            Content::Text(ref text) => Some(text.len()),
            Content::Media { .. } => None,
        })
        .sum()
}
