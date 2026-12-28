//! All sessions in `fi.db`. Its schema has one module per version, each changing what the one
//! before it left. A released module never changes, so every database gets the same schema, new
//! or old.

mod v1;
mod v2;

use std::{path::PathBuf, time::Duration};

use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::value::RawValue;

use crate::{NewSession, StoreError};

/// The version this fi reads, kept in `user_version`.
const VERSION: i64 = 2;

/// From the head of a session back to its last compaction, oldest first.
const CONTEXT: &str = "
with recursive path(id, parent, kind, body) as (
  select e.id, e.parent, e.kind, e.body from session s join entry e on e.id = s.head where s.id = ?1
  union all
  select e.id, e.parent, e.kind, e.body from path p join entry e on e.id = p.parent where p.kind <> 'compaction'
) select kind, body from path order by id
";

/// The database.
#[derive(Debug)]
pub(crate) struct Database {
    connection: Connection,
}

/// One session in the database.
#[derive(Debug)]
pub(crate) struct Journal {
    connection: Connection,
    session: i64,
}

impl Database {
    /// Opens the database at `path`, and creates or upgrades it.
    pub(crate) fn open(path: PathBuf) -> Result<Self, StoreError> {
        let failed = |source: rusqlite::Error| StoreError::Open {
            path: path.clone(),
            source: source.into(),
        };
        let mut connection = Connection::open(&path).map_err(failed)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(failed)?;
        connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(failed)?;
        let found = upgrade(&mut connection).map_err(failed)?;
        if found != VERSION {
            return Err(StoreError::Version {
                path,
                found,
                reads: VERSION,
            });
        }
        // After the version check, so that a database of another version stays as it is.
        connection
            .execute_batch("pragma journal_mode = wal")
            .map_err(failed)?;
        Ok(Self { connection })
    }

    /// The highest number of a session of the database, or 0.
    pub(crate) fn last_session(&self) -> Result<i64, StoreError> {
        self.connection
            .query_row("select coalesce(max(id), 0) from session", [], |row| {
                row.get(0)
            })
            .map_err(|source| StoreError::Create(source.into()))
    }

    /// Stores a new session.
    pub(crate) fn create(self, session: &NewSession<'_>) -> Result<Journal, StoreError> {
        let NewSession {
            id,
            uuid,
            cwd,
            system,
            tools,
        } = *session;
        self.connection
            .execute(
                "insert into session (id, uuid, cwd, created_at, system, tools) \
                 values (?1, ?2, ?3, unixepoch(), ?4, ?5)",
                params![id, uuid.to_string(), cwd, system, tools],
            )
            .map_err(|source| StoreError::Create(source.into()))?;
        Ok(Journal {
            connection: self.connection,
            session: id,
        })
    }
}

impl Journal {
    /// The kind and body of each entry from the last compaction to the head, oldest first.
    pub(crate) fn context(&self) -> Result<Vec<(String, String)>, StoreError> {
        let failed = |source: rusqlite::Error| StoreError::Context(source.into());
        let mut statement = self.connection.prepare(CONTEXT).map_err(failed)?;
        let rows = statement
            .query_map([self.session], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    /// Adds an entry after the head, and returns its number.
    pub(crate) fn append(&mut self, kind: &str, body: &RawValue) -> Result<i64, StoreError> {
        let failed = |source: rusqlite::Error| StoreError::Append(source.into());
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        transaction
            .execute(
                "insert into entry (session, parent, created_at, kind, body) \
                 values (?1, (select head from session where id = ?1), unixepoch(), ?2, ?3)",
                params![self.session, kind, body.get()],
            )
            .map_err(failed)?;
        let entry = transaction.last_insert_rowid();
        transaction
            .execute(
                "update session set head = ?2 where id = ?1",
                [self.session, entry],
            )
            .map_err(failed)?;
        transaction.commit().map_err(failed)?;
        Ok(entry)
    }
}

/// Brings a database up to date, an empty one included. Returns the version it has then: another
/// than [`VERSION`] if a newer fi wrote it.
fn upgrade(connection: &mut Connection) -> Result<i64, rusqlite::Error> {
    // Immediate, so that two processes do not both upgrade it.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let mut version = found;
    loop {
        match version {
            0 => v1::upgrade(&transaction)?,
            1 => v2::upgrade(&transaction)?,
            _ => break,
        }
        version += 1;
    }
    if version != found {
        transaction.pragma_update(None, "user_version", version)?;
        transaction.commit()?;
    }
    Ok(version)
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use uuid::Uuid;

    use super::{VERSION, upgrade, v1};

    fn uuids(database: &Connection) -> Vec<Uuid> {
        let mut statement = database
            .prepare("select uuid from session order by id")
            .unwrap();
        let stored = statement.query_map([], |row| row.get::<_, String>(0));
        stored
            .unwrap()
            .map(|uuid| uuid.unwrap().parse().unwrap())
            .collect()
    }

    #[test]
    fn version_1_gets_uuids_and_keeps_its_sessions() {
        let mut database = Connection::open_in_memory().unwrap();
        v1::upgrade(&database).unwrap();
        database
            .execute_batch(
                "insert into session values (1, '/a', 0, 's', '[]', null), (2, '/b', 0, 's', '[]', null);
                 insert into entry values (1, 1, null, 0, 'user', '[]');
                 update session set head = 1 where id = 1;
                 pragma user_version = 1;",
            )
            .unwrap();

        assert_eq!(upgrade(&mut database).unwrap(), VERSION);
        let given = uuids(&database);
        assert_eq!(given.len(), 2);
        assert_ne!(given[0], given[1]);
        let head: (String, i64) = database
            .query_row(
                "select s.cwd, e.id from session s join entry e on e.id = s.head",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(head, ("/a".to_owned(), 1));
        // Only once.
        assert_eq!(upgrade(&mut database).unwrap(), VERSION);
        assert_eq!(uuids(&database), given);
    }
}
