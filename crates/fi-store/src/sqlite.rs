// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! All sessions in `fi.db`. Its schema has one module per version, each changing what the one
//! before it left. A released module never changes, so every database gets the same schema, new
//! or old.

pub(crate) mod schema;
mod v1;
mod v2;

use std::{
    cell::{RefCell, RefMut},
    error::Error,
    fmt,
    io::Write,
    path::PathBuf,
};

use diesel::{
    Connection as _, ExpressionMethods as _, QueryDsl as _, QueryResult, QueryableByName,
    RunQueryDsl as _, SelectableHelper as _, SqliteConnection,
    connection::SimpleConnection as _,
    dsl::{exists, max, select, sql},
    sql_query,
    sql_types::{BigInt, Integer, Nullable, Text},
};
// Builds SQLite into the program.
use libsqlite3_sys as _;
use serde_json::value::RawValue;
use uuid::Uuid;

use self::schema::{entry, session};
use crate::{
    NewSession, Row, StoreError, Stored,
    jsonl::{now, v1 as line},
};

/// The version this fi reads, kept in `user_version`.
const VERSION: i64 = 2;

/// How each connection starts. The first is how many milliseconds to wait for another process:
/// [`Database::clean`] holds a large database for seconds.
const START: &str = "pragma busy_timeout = 30000; pragma foreign_keys = on";

/// From the head of a session back to its last compaction, oldest first.
const CONTEXT: &str = "
with recursive path(id, parent, kind, body) as (
  select e.id, e.parent, e.kind, e.body from session s join entry e on e.id = s.head where s.id = $1
  union all
  select e.id, e.parent, e.kind, e.body from path p join entry e on e.id = p.parent where p.kind <> 'compaction'
) select kind, body from path order by id
";

/// From an entry of a session, or from its head, back to its first, oldest first.
const HISTORY: &str = "
with recursive path(id, parent, created_at, kind, body) as (
  select e.id, e.parent, e.created_at, e.kind, e.body from session s
  join entry e on e.id = coalesce(?2, s.head) and e.session = s.id where s.id = ?1
  union all
  select e.id, e.parent, e.created_at, e.kind, e.body from path p join entry e on e.id = p.parent
) select id, created_at, kind, body from path order by id
";

/// The database.
#[derive(Debug)]
pub(crate) struct Database(Connection);

/// One session in the database.
#[derive(Debug)]
pub(crate) struct Journal {
    connection: Connection,
    session: i64,
}

/// Diesel changes the connection even to read, which callers need not know.
struct Connection(RefCell<SqliteConnection>);

impl Connection {
    /// The connection, for one query or transaction.
    fn get(&self) -> RefMut<'_, SqliteConnection> {
        self.0.borrow_mut()
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Connection")
    }
}

/// An entry as [`CONTEXT`] gives it.
#[derive(QueryableByName)]
struct Current {
    #[diesel(sql_type = Text)]
    kind: String,
    #[diesel(sql_type = Text)]
    body: String,
}

/// An entry as [`HISTORY`] gives it.
#[derive(QueryableByName)]
struct Past {
    #[diesel(sql_type = BigInt)]
    id: i64,
    #[diesel(sql_type = BigInt)]
    created_at: i64,
    #[diesel(sql_type = Text)]
    kind: String,
    #[diesel(sql_type = Text)]
    body: String,
}

impl Database {
    /// Opens the database at `path`, and creates or upgrades it.
    pub(crate) fn open(path: PathBuf) -> Result<Self, StoreError> {
        let opened = || -> Result<(SqliteConnection, i64), Box<dyn Error + Send + Sync>> {
            let mut connection =
                SqliteConnection::establish(path.to_str().ok_or("the path is not UTF-8")?)?;
            connection.batch_execute(START)?;
            let version = upgrade(&mut connection)?;
            // After the version check, so that a database of another version stays as it is.
            if version == VERSION {
                connection.batch_execute("pragma journal_mode = wal")?;
            }
            Ok((connection, version))
        };
        match opened() {
            Ok((connection, VERSION)) => Ok(Self(Connection(RefCell::new(connection)))),
            Ok((_, found)) => Err(StoreError::Version {
                path,
                found,
                reads: VERSION,
            }),
            Err(source) => Err(StoreError::Open { path, source }),
        }
    }

    /// The highest number of a session of the database, or 0.
    pub(crate) fn last_session(&self) -> Result<i64, StoreError> {
        session::table
            .select(max(session::id))
            .first(&mut *self.0.get())
            .map(|last: Option<i64>| last.unwrap_or(0))
            .map_err(|source| StoreError::Create(source.into()))
    }

    /// Whether session `id` is in the database.
    pub(crate) fn has(&self, id: i64) -> Result<bool, StoreError> {
        select(exists(session::table.find(id)))
            .get_result(&mut *self.0.get())
            .map_err(|source| StoreError::Context(source.into()))
    }

    /// The numbers of the sessions of the directory `cwd`.
    pub(crate) fn sessions_of(&self, cwd: &str) -> Result<Vec<i64>, StoreError> {
        session::table
            .filter(session::cwd.eq(cwd))
            .select(session::id)
            .load(&mut *self.0.get())
            .map_err(|source| StoreError::List(source.into()))
    }

    /// What session `id` is stored with.
    pub(crate) fn stored(&self, id: i64) -> Result<Stored, StoreError> {
        session::table
            .find(id)
            .select(Stored::as_select())
            .first(&mut *self.0.get())
            .map_err(|source| StoreError::Context(source.into()))
    }

    /// The journal of the stored session `id`.
    pub(crate) fn journal(self, id: i64) -> Journal {
        Journal {
            connection: self.0,
            session: id,
        }
    }

    pub(crate) fn context(&self, id: i64) -> Result<Vec<(String, String)>, StoreError> {
        context(&self.0, id)
    }

    /// Writes session `id` as the lines of a `session.jsonl`.
    pub(crate) fn export(&self, id: i64, out: &mut impl Write) -> Result<(), StoreError> {
        type Entries = Vec<(i64, Option<i64>, i64, String, String)>;
        // One transaction, so that the head is one of the entries written. It ends before the
        // writing, which a slow reader can hold up for long.
        let (stored, created_at, head, entries): (Stored, i64, Option<i64>, Entries) = self
            .0
            .get()
            .transaction(|connection| {
                let (stored, created_at, head) = session::table
                    .find(id)
                    .select((Stored::as_select(), session::created_at, session::head))
                    .first(connection)?;
                let entries = entry::table
                    .filter(entry::session.eq(id))
                    .order(entry::id)
                    .select((
                        entry::id,
                        entry::parent,
                        entry::created_at,
                        entry::kind,
                        entry::body,
                    ))
                    .load(connection)?;
                Ok((stored, created_at, head, entries))
            })
            .map_err(|source: diesel::result::Error| StoreError::Context(source.into()))?;
        let session = NewSession {
            id,
            uuid: Uuid::parse_str(&stored.uuid)
                .map_err(|source| StoreError::Context(source.into()))?,
            cwd: &stored.cwd,
            system: &stored.system,
            tools: &stored.tools,
        };
        let mut lines: String = line::header(&session, seconds(created_at));
        for (id, parent, created_at, kind, body) in entries {
            let body: &RawValue = serde_json::from_str(&body).map_err(StoreError::Encode)?;
            let entry = line::Entry {
                parent,
                created_at: seconds(created_at),
                kind: &kind,
                body,
            };
            lines.push_str(&line::entry(id, &entry));
        }
        lines.extend(head.map(line::head));
        out.write_all(lines.as_bytes()).map_err(StoreError::Write)
    }

    /// Deletes session `id` and its entries. Some of their bytes stay until [`Self::clean`].
    pub(crate) fn remove(&self, id: i64) -> Result<(), StoreError> {
        let mut connection = self.0.get();
        // Checking foreign keys would read all entries for each one deleted, see docs/THINKING.md.
        // The pragma does nothing inside a transaction.
        connection
            .batch_execute("pragma foreign_keys = off")
            .and_then(|()| {
                connection.immediate_transaction(|connection| {
                    diesel::delete(entry::table.filter(entry::session.eq(id)))
                        .execute(connection)?;
                    diesel::delete(session::table.find(id)).execute(connection)?;
                    Ok(())
                })
            })
            .map_err(|source| StoreError::Remove {
                id,
                source: source.into(),
            })
    }

    /// Writes the files again without what was deleted. Overwriting it instead would miss the
    /// copies that SQLite leaves in its pages when it moves entries.
    pub(crate) fn clean(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        let mut connection = self.0.get();
        connection.batch_execute("vacuum")?;
        // The old pages stay in the database until the WAL is copied over them.
        let (blocked, _, _): (i32, i32, i32) =
            sql::<(Integer, Integer, Integer)>("pragma wal_checkpoint(truncate)")
                .get_result(&mut *connection)?;
        if blocked != 0_i32 {
            return Err("another process is reading the database".into());
        }
        Ok(())
    }

    /// Stores a new session.
    pub(crate) fn create(self, new: &NewSession<'_>) -> Result<Journal, StoreError> {
        let NewSession {
            id,
            uuid,
            cwd,
            system,
            tools,
        } = *new;
        diesel::insert_into(session::table)
            .values((
                session::id.eq(id),
                session::uuid.eq(uuid.to_string()),
                session::cwd.eq(cwd),
                session::created_at.eq(time()),
                session::system.eq(system),
                session::tools.eq(tools),
            ))
            .execute(&mut *self.0.get())
            .map_err(|source| StoreError::Create(source.into()))?;
        Ok(self.journal(id))
    }
}

impl Journal {
    /// The kind and body of each entry from the last compaction to the head, oldest first.
    pub(crate) fn context(&self) -> Result<Vec<(String, String)>, StoreError> {
        context(&self.connection, self.session)
    }

    /// Each entry from the first to `to`, or to the head, oldest first. Nothing when `to` is not
    /// one of the session.
    pub(crate) fn history(&self, to: Option<i64>) -> Result<Vec<Row>, StoreError> {
        let rows: Vec<Past> = sql_query(HISTORY)
            .bind::<BigInt, _>(self.session)
            .bind::<Nullable<BigInt>, _>(to)
            .load(&mut *self.connection.get())
            .map_err(|source| StoreError::Context(source.into()))?;
        Ok(rows
            .into_iter()
            .map(|past| (past.id, seconds(past.created_at), past.kind, past.body))
            .collect())
    }

    /// Moves the head to entry `id`. False when it is not one of the session.
    pub(crate) fn branch(&self, id: i64) -> Result<bool, StoreError> {
        let known = entry::table
            .find(id)
            .filter(entry::session.eq(self.session));
        diesel::update(session::table.find(self.session).filter(exists(known)))
            .set(session::head.eq(id))
            .execute(&mut *self.connection.get())
            .map(|moved| moved == 1)
            .map_err(|source| StoreError::Append(source.into()))
    }

    /// Adds an entry after the head, and returns its number.
    pub(crate) fn append(&self, kind: &str, body: &RawValue) -> Result<i64, StoreError> {
        let session = session::table.find(self.session);
        self.connection
            .get()
            .immediate_transaction(|connection| {
                let parent: Option<i64> = session.select(session::head).first(connection)?;
                let id: i64 = diesel::insert_into(entry::table)
                    .values((
                        entry::session.eq(self.session),
                        entry::parent.eq(parent),
                        entry::created_at.eq(time()),
                        entry::kind.eq(kind),
                        entry::body.eq(body.get()),
                    ))
                    .returning(entry::id)
                    .get_result(connection)?;
                diesel::update(session)
                    .set(session::head.eq(id))
                    .execute(connection)?;
                Ok(id)
            })
            .map_err(|source: diesel::result::Error| StoreError::Append(source.into()))
    }
}

/// The kind and body of each entry from the last compaction to the head of `session`, oldest first.
fn context(connection: &Connection, session: i64) -> Result<Vec<(String, String)>, StoreError> {
    let rows: Vec<Current> = sql_query(CONTEXT)
        .bind::<BigInt, _>(session)
        .load(&mut *connection.get())
        .map_err(|source| StoreError::Context(source.into()))?;
    Ok(rows.into_iter().map(|row| (row.kind, row.body)).collect())
}

/// Now, as the database keeps it.
fn time() -> i64 {
    i64::try_from(now()).unwrap_or(i64::MAX)
}

/// A time of the database, which is never before 1970.
fn seconds(time: i64) -> u64 {
    u64::try_from(time).unwrap_or_default()
}

/// Brings a database up to date, an empty one included. Returns the version it has then: another
/// than [`VERSION`] if a newer fi wrote it.
fn upgrade(connection: &mut SqliteConnection) -> QueryResult<i64> {
    // Immediate, so that two processes do not both upgrade it.
    connection.immediate_transaction(|connection| {
        let found: i64 = sql::<BigInt>("pragma user_version").get_result(connection)?;
        let mut version = found;
        loop {
            match version {
                0 => v1::upgrade(connection)?,
                1 => v2::upgrade(connection)?,
                _ => break,
            }
            version += 1;
        }
        if version != found {
            connection.batch_execute(&format!("pragma user_version = {version}"))?;
        }
        Ok(version)
    })
}

#[cfg(test)]
mod tests {
    use std::{env, fs, process};

    use diesel::{
        Connection as _, ExpressionMethods as _, JoinOnDsl as _, NullableExpressionMethods as _,
        QueryDsl as _, RunQueryDsl as _, SqliteConnection, connection::SimpleConnection as _,
        dsl::sql, sql_types::Text,
    };
    use uuid::Uuid;

    use super::{
        Database, VERSION,
        schema::{entry, session},
        upgrade, v1,
    };
    use crate::StoreError;

    fn uuids(database: &mut SqliteConnection) -> Vec<Uuid> {
        let stored: Vec<String> = session::table
            .order(session::id)
            .select(session::uuid)
            .load(database)
            .unwrap();
        stored.iter().map(|uuid| uuid.parse().unwrap()).collect()
    }

    #[test]
    fn version_1_gets_uuids_and_keeps_its_sessions() {
        let mut database = SqliteConnection::establish(":memory:").unwrap();
        v1::upgrade(&mut database).unwrap();
        database
            .batch_execute(
                "insert into session values (1, '/a', 0, 's', '[]', null), (2, '/b', 0, 's', '[]', null);
                 insert into entry values (1, 1, null, 0, 'user', '[]');
                 update session set head = 1 where id = 1;
                 pragma user_version = 1;",
            )
            .unwrap();

        assert_eq!(upgrade(&mut database).unwrap(), VERSION);
        let given = uuids(&mut database);
        assert_eq!(given.len(), 2);
        assert_ne!(given[0], given[1]);
        let head: (String, i64) = session::table
            .inner_join(entry::table.on(session::head.eq(entry::id.nullable())))
            .select((session::cwd, entry::id))
            .first(&mut database)
            .unwrap();
        assert_eq!(head, ("/a".to_owned(), 1));
        // Only once.
        assert_eq!(upgrade(&mut database).unwrap(), VERSION);
        assert_eq!(uuids(&mut database), given);
    }

    #[test]
    fn only_a_database_of_this_version_gets_a_wal() {
        let path = env::temp_dir().join(format!("fi-wal-{}.db", process::id()));
        let mode = |connection: &mut SqliteConnection| -> String {
            sql::<Text>("pragma journal_mode")
                .get_result(connection)
                .unwrap()
        };
        let database = Database::open(path.clone()).unwrap();
        assert_eq!(mode(&mut database.0.get()), "wal");
        assert_eq!(format!("{database:?}"), "Database(Connection)");
        drop(database);

        fs::remove_file(&path).unwrap();
        let mut newer = SqliteConnection::establish(path.to_str().unwrap()).unwrap();
        newer.batch_execute("pragma user_version = 9").unwrap();
        let refused = Database::open(path.clone());
        assert!(
            matches!(refused, Err(StoreError::Version { found: 9, .. })),
            "{refused:?}"
        );
        assert_eq!(mode(&mut newer), "delete");
        drop(newer);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_reader_that_blocks_the_cleaning_is_reported() {
        let path = env::temp_dir().join(format!("fi-clean-{}.db", process::id()));
        let database = Database::open(path.clone()).unwrap();
        let wait = "pragma busy_timeout = 0";
        database.0.get().batch_execute(wait).unwrap();
        let mut reader = SqliteConnection::establish(path.to_str().unwrap()).unwrap();
        reader
            .batch_execute("begin; select count(*) from session")
            .unwrap();
        assert!(database.clean().is_err());
        reader.batch_execute("commit").unwrap();
        database.clean().unwrap();
        drop((reader, database));
        fs::remove_file(&path).unwrap();
    }
}
