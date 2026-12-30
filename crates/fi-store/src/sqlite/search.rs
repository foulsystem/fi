// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The queries of the search.

use diesel::{
    OptionalExtension as _, QueryDsl as _, QueryResult, QueryableByName, RunQueryDsl as _,
    SqliteConnection,
    connection::SimpleConnection as _,
    dsl::{exists, select},
    sql_query,
    sql_types::{BigInt, Nullable, Text},
};

use super::{
    Database,
    schema::{entry, project},
};
use crate::{Hit, Search, StoreError, decode, derived};

/// The most characters of an excerpt.
const EXCERPT: usize = 300;

/// The best entry of each session that matches `?1`, in the project `?2` and from the time `?3`,
/// the best first, `?4` at most.
const FOUND: &str = "
with hit as materialized (select rowid, rank from search where search match ?1),
best as (
  select e.session as session, e.id as entry, min(h.rank) as rank
  from hit h join entry e on e.id = h.rowid join session s on s.id = e.session
  where (?2 is null or s.project = ?2) and (?3 is null or e.created_at >= ?3)
  group by e.session
)
select b.session, b.entry,
  strftime('%Y-%m-%d', e.created_at / 1000, 'unixepoch', 'localtime') as date,
  p.name as project, s.title, e.kind, e.body
from best b
join entry e on e.id = b.entry
join session s on s.id = b.session
join project p on p.id = s.project
order by b.rank, b.entry desc limit ?4
";

/// An entry as [`FOUND`] gives it.
#[derive(QueryableByName)]
struct Found {
    #[diesel(sql_type = BigInt)]
    session: i64,
    #[diesel(sql_type = BigInt)]
    entry: i64,
    #[diesel(sql_type = Text)]
    date: String,
    #[diesel(sql_type = Text)]
    project: String,
    #[diesel(sql_type = Nullable<Text>)]
    title: Option<String>,
    #[diesel(sql_type = Text)]
    kind: String,
    #[diesel(sql_type = Text)]
    body: String,
}

/// A day as its first millisecond in the local time zone, or nothing.
#[derive(QueryableByName)]
struct Day {
    #[diesel(sql_type = Nullable<BigInt>)]
    start: Option<i64>,
}

#[derive(QueryableByName)]
struct Excerpt {
    #[diesel(sql_type = Text)]
    words: String,
}

impl Database {
    /// The hits of `search`, whose words are the FTS5 query `query`.
    pub(crate) fn search(&self, query: &str, search: &Search<'_>) -> Result<Vec<Hit>, StoreError> {
        let failed = |source: diesel::result::Error| StoreError::Search(source.into());
        let connection = &mut *self.0.get();
        if let Some(id) = search.project {
            let known: bool = select(exists(project::table.find(id)))
                .get_result(connection)
                .map_err(failed)?;
            if !known {
                return Err(StoreError::NoProject(id));
            }
        }
        let since: Option<i64> = search
            .since
            .map(|day| {
                let start = sql_query(
                    "select iif(date(?1) = ?1, unixepoch(?1, 'utc') * 1000, null) as start",
                )
                .bind::<Text, _>(day)
                .get_result::<Day>(connection)
                .map_err(failed)?
                .start;
                start.ok_or_else(|| StoreError::Date(day.to_owned()))
            })
            .transpose()?;
        let found: Vec<Found> = sql_query(FOUND)
            .bind::<Text, _>(query)
            .bind::<Nullable<BigInt>, _>(search.project)
            .bind::<Nullable<BigInt>, _>(since)
            .bind::<BigInt, _>(i64::from(search.limit))
            .load(connection)
            .map_err(failed)?;
        // The index keeps no text, so another one, of one entry at a time, gives the excerpts.
        connection
            .batch_execute(
                "create virtual table if not exists temp.excerpt using fts5(
                   text, tokenize = 'unicode61 remove_diacritics 2')",
            )
            .map_err(failed)?;
        found
            .into_iter()
            .map(|found| {
                let entry = decode((found.kind, found.body))?;
                let text: String = derived::searched(&entry).unwrap_or_default();
                Ok(Hit {
                    session: found.session,
                    entry: found.entry,
                    date: found.date,
                    project: found.project,
                    title: found.title,
                    excerpt: excerpt(connection, query, &text).map_err(failed)?,
                })
            })
            .collect()
    }

    pub(crate) fn session_of(&self, id: i64) -> Result<i64, StoreError> {
        entry::table
            .find(id)
            .select(entry::session)
            .first(&mut *self.0.get())
            .optional()
            .map_err(|source| StoreError::Search(source.into()))?
            .ok_or(StoreError::NoSuchEntry(id))
    }
}

/// The part of `text` around what `query` finds in it, on one line.
fn excerpt(connection: &mut SqliteConnection, query: &str, text: &str) -> QueryResult<String> {
    connection.batch_execute("delete from temp.excerpt")?;
    sql_query("insert into temp.excerpt (text) values (?)")
        .bind::<Text, _>(text)
        .execute(connection)?;
    let found: Option<Excerpt> = sql_query(
        "select snippet(excerpt, 0, '', '', '…', 30) as words from temp.excerpt \
         where excerpt match ?",
    )
    .bind::<Text, _>(query)
    .get_result(connection)
    .optional()?;
    let words: String = found.map_or_default(|found| found.words);
    let line: Vec<&str> = words
        .split(|character: char| character.is_whitespace() || character.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    Ok(line.join(" ").chars().take(EXCERPT).collect())
}
