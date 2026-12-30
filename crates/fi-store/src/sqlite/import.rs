// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The rows of an imported session.

use std::time::SystemTime;

use diesel::{
    ExpressionMethods as _, OptionalExtension as _, QueryDsl as _, QueryResult, RunQueryDsl as _,
    SqliteConnection,
    connection::SimpleConnection as _,
    dsl::sql,
    sql_query,
    sql_types::{BigInt, Bool, Text},
};
use fi_core::{Effort, Entry, Foreign, Reported};
use uuid::Uuid;

use super::{
    Database, counted, erase, machine_of, millis,
    project::project_of,
    records::{failed, lasted, word},
    schema::{entry, request, session},
    time,
};
use crate::{Emit, Ending, Source, StoreError, derived, machine::Machine, tagged};

/// An imported session that is stored.
pub(crate) struct Known {
    pub(crate) number: i64,
    /// Whether fi continued it.
    pub(crate) continued: bool,
}

/// Why a session was not stored.
enum Aborted<E> {
    Database(diesel::result::Error),
    Read(E),
    /// Another process stored it, or fi continued it, meanwhile.
    Taken,
}

impl<E> From<diesel::result::Error> for Aborted<E> {
    fn from(source: diesel::result::Error) -> Self {
        Self::Database(source)
    }
}

/// Whether the transaction that wrote a session kept what it wrote.
fn kept<E: From<StoreError>>(written: Result<(), Aborted<E>>) -> Result<bool, E> {
    match written {
        Ok(()) => Ok(true),
        Err(Aborted::Taken) => Ok(false),
        Err(Aborted::Read(error)) => Err(error),
        Err(Aborted::Database(source)) => Err(StoreError::Import(source.into()).into()),
    }
}

impl Database {
    /// The session that `origin` names `id`, when it is stored.
    pub(crate) fn imported(&self, origin: &str, id: &str) -> Result<Option<Known>, StoreError> {
        session::table
            .filter(session::origin.eq(origin))
            .filter(session::imported_id.eq(id))
            .select((session::id, session::fi_version.is_not_null()))
            .first::<(i64, bool)>(&mut *self.0.get())
            .optional()
            .map(|found| found.map(|(number, continued)| Known { number, continued }))
            .map_err(|source| StoreError::Import(source.into()))
    }

    /// Whether a row of session `number` is of `time`.
    pub(crate) fn seen(&self, number: i64, time: SystemTime) -> Result<bool, StoreError> {
        let time: i64 = millis(time);
        sql::<Bool>("select exists (select 1 from entry where session = ")
            .bind::<BigInt, _>(number)
            .sql(" and created_at = ")
            .bind::<BigInt, _>(time)
            .sql(" union all select 1 from request where session = ")
            .bind::<BigInt, _>(number)
            .sql(" and started_at = ")
            .bind::<BigInt, _>(time)
            .sql(")")
            .get_result(&mut *self.0.get())
            .map_err(|source| StoreError::Import(source.into()))
    }

    /// Stores `source` as session `number`. False when another process stored it first.
    pub(crate) fn add<E: From<StoreError>>(
        &self,
        number: i64,
        source: &Source<'_>,
        read: &mut impl FnMut(Emit<'_>) -> Result<Ending, E>,
    ) -> Result<bool, E> {
        kept(self.0.get().immediate_transaction(|connection| {
            let taken: Option<i64> = session::table
                .filter(session::origin.eq(source.origin))
                .filter(session::imported_id.eq(source.id))
                .select(session::id)
                .first(connection)
                .optional()?;
            if taken.is_some() {
                return Err(Aborted::Taken);
            }
            let project: i64 = project(connection, source)?;
            let machine = machine_of(connection, Machine::this().as_ref(), time())?;
            let created_at: i64 = millis(source.created_at);
            diesel::insert_into(session::table)
                .values((
                    session::id.eq(number),
                    session::uuid.eq(Uuid::new_v4().to_string()),
                    session::project.eq(project),
                    session::origin.eq(source.origin),
                    session::imported_id.eq(source.id),
                    session::cwd.eq(source.cwd),
                    session::created_at.eq(created_at),
                    session::last_active_at.eq(created_at),
                    session::system.eq(""),
                    session::tools.eq("[]"),
                    session::machine.eq(machine),
                ))
                .execute(connection)?;
            fill(connection, number, created_at, read)
        }))
    }

    /// Stores the rows of session `number` again. False when fi continued it meanwhile.
    pub(crate) fn replace<E: From<StoreError>>(
        &self,
        number: i64,
        source: &Source<'_>,
        read: &mut impl FnMut(Emit<'_>) -> Result<Ending, E>,
    ) -> Result<bool, E> {
        kept(self.0.get().immediate_transaction(|connection| {
            let continued: bool = session::table
                .find(number)
                .select(session::fi_version.is_not_null())
                .first(connection)?;
            if continued {
                return Err(Aborted::Taken);
            }
            connection.batch_execute(&erase(number))?;
            let project: i64 = project(connection, source)?;
            let created_at: i64 = millis(source.created_at);
            diesel::update(session::table.find(number))
                .set((
                    session::project.eq(project),
                    session::cwd.eq(source.cwd),
                    session::title.eq(None::<String>),
                    session::created_at.eq(created_at),
                ))
                .execute(connection)?;
            fill(connection, number, created_at, read)
        }))
    }

    pub(crate) fn link(&self, origin: &str, child: &str, parent: &str) -> Result<(), StoreError> {
        sql_query(
            "update session set parent = (select id from session where origin = ?1 \
             and imported_id = ?3) where origin = ?1 and imported_id = ?2 and parent is null \
             and imported_id <> ?3",
        )
        .bind::<Text, _>(origin)
        .bind::<Text, _>(child)
        .bind::<Text, _>(parent)
        .execute(&mut *self.0.get())
        .map(|_| ())
        .map_err(|source| StoreError::Import(source.into()))
    }
}

/// The project of `source`.
fn project(connection: &mut SqliteConnection, source: &Source<'_>) -> QueryResult<i64> {
    let places = source.places;
    let path = places.directory.as_deref().unwrap_or(source.cwd);
    project_of(
        connection,
        path,
        places.remote.as_deref(),
        millis(source.created_at),
    )
}

/// Stores the rows that `read` gives in session `number`, then its head.
fn fill<E: From<StoreError>>(
    connection: &mut SqliteConnection,
    number: i64,
    created_at: i64,
    read: &mut impl FnMut(Emit<'_>) -> Result<Ending, E>,
) -> Result<(), Aborted<E>> {
    // The number in the database of each entry given.
    let mut entries: Vec<i64> = Vec::new();
    let ending: Ending = read(&mut |row| match row {
        Foreign::Entry { parent, at, entry } => {
            let parent = parent.and_then(|parent| entries.get(parent)).copied();
            let id = store_entry(connection, number, parent, millis(at), &entry)?;
            entries.push(id);
            Ok(())
        }
        Foreign::Request { entry, request } => {
            let entry = entry.and_then(|entry| entries.get(entry)).copied();
            store_request(connection, number, entry, &request)
                .map_err(|source| StoreError::Import(source.into()))
        }
    })
    .map_err(Aborted::Read)?;
    let head: Option<i64> = ending.head.and_then(|head| entries.get(head)).copied();
    diesel::update(session::table.find(number))
        .set((
            session::head.eq(head),
            session::last_active_at.eq(ending.latest.map_or(created_at, millis)),
        ))
        .execute(connection)?;
    Ok(())
}

fn store_entry(
    connection: &mut SqliteConnection,
    number: i64,
    parent: Option<i64>,
    at: i64,
    entry: &Entry,
) -> Result<i64, StoreError> {
    let output: Option<i64> = if let Entry::Assistant { usage, .. } = *entry {
        counted(usage.output)
    } else {
        None
    };
    let json: String = serde_json::to_string(entry).map_err(StoreError::Encode)?;
    let mut id: i64 = 0;
    for (kind, body) in tagged(&json)? {
        id = diesel::insert_into(entry::table)
            .values((
                entry::session.eq(number),
                entry::parent.eq(parent),
                entry::created_at.eq(at),
                entry::kind.eq(kind),
                entry::body.eq(body.get()),
                entry::message_tokens.eq(output),
            ))
            .returning(entry::id)
            .get_result(connection)
            .map_err(|source| StoreError::Import(source.into()))?;
    }
    derived::store(connection, number, id, entry)
        .map_err(|source| StoreError::Import(source.into()))?;
    Ok(id)
}

fn store_request(
    connection: &mut SqliteConnection,
    number: i64,
    entry: Option<i64>,
    reported: &Reported,
) -> QueryResult<()> {
    let count = |tokens: u64| i64::try_from(tokens).unwrap_or(i64::MAX);
    let tokens = reported.tokens;
    let ended = reported.ended.as_ref();
    diesel::insert_into(request::table)
        .values((
            (
                request::session.eq(number),
                request::entry.eq(entry),
                request::purpose.eq(&reported.purpose),
                request::provider.eq(&reported.provider),
                // Another agent does not say.
                request::subscription.eq(false),
                request::model.eq(&reported.model),
                request::answered_by.eq(reported.answered_by.as_deref()),
                request::effort.eq(reported.effort.map(Effort::name)),
            ),
            (
                request::started_at.eq(millis(reported.started_at)),
                request::duration_ms.eq(reported.duration.map(lasted)),
                request::stop.eq(ended.and_then(|ended| ended.as_ref().ok().map(|&s| word(s)))),
                request::error.eq(ended.and_then(|ended| ended.as_ref().err().map(failed))),
                request::request_id.eq(reported.request_id.as_deref()),
                request::reported_cost.eq(reported.cost.map(|cost| count(cost.0))),
            ),
            (
                request::input.eq(tokens.map(|tokens| count(tokens.input))),
                request::output.eq(tokens.map(|tokens| count(tokens.output))),
                request::thinking.eq(tokens.and_then(|tokens| tokens.thinking).map(count)),
                request::cache_read.eq(tokens.map(|tokens| count(tokens.cache_read))),
                request::cache_write_5m.eq(tokens.map(|tokens| count(tokens.cache_write_5m))),
                request::cache_write_1h.eq(tokens.map(|tokens| count(tokens.cache_write_1h))),
            ),
        ))
        .execute(connection)
        .map(|_| ())
}
