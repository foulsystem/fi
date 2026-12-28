//! All sessions in `fi.db`. Its schema has one module per version, each changing what the one
//! before it left. A released module never changes, so every database gets the same schema, new
//! or old.

mod v1;
mod v2;

use std::{error::Error, io::Write, path::PathBuf, time::Duration};

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use serde_json::value::RawValue;
use uuid::Uuid;

use crate::{NewSession, StoreError, Stored, jsonl::v1 as line};

/// The version this fi reads, kept in `user_version`.
const VERSION: i64 = 2;

/// How long to wait for another process. [`Database::clean`] holds a large database for seconds.
const BUSY: Duration = Duration::from_secs(30);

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
        connection.busy_timeout(BUSY).map_err(failed)?;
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

    /// Whether session `id` is in the database.
    pub(crate) fn has(&self, id: i64) -> Result<bool, StoreError> {
        self.connection
            .query_row(
                "select exists(select 1 from session where id = ?1)",
                [id],
                |row| row.get(0),
            )
            .map_err(|source| StoreError::Context(source.into()))
    }

    /// The numbers of the sessions of the directory `cwd`.
    pub(crate) fn sessions_of(&self, cwd: &str) -> Result<Vec<i64>, StoreError> {
        let failed = |source: rusqlite::Error| StoreError::List(source.into());
        let mut statement = self
            .connection
            .prepare("select id from session where cwd = ?1")
            .map_err(failed)?;
        let rows = statement
            .query_map([cwd], |row| row.get(0))
            .map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    /// What session `id` is stored with.
    pub(crate) fn stored(&self, id: i64) -> Result<Stored, StoreError> {
        self.connection
            .query_row(
                "select uuid, cwd, system, tools from session where id = ?1",
                [id],
                |row| {
                    Ok(Stored {
                        uuid: row.get(0)?,
                        cwd: row.get(1)?,
                        system: row.get(2)?,
                        tools: row.get(3)?,
                    })
                },
            )
            .map_err(|source| StoreError::Context(source.into()))
    }

    /// The journal of the stored session `id`.
    pub(crate) fn journal(self, id: i64) -> Journal {
        Journal {
            connection: self.connection,
            session: id,
        }
    }

    pub(crate) fn context(&self, id: i64) -> Result<Vec<(String, String)>, StoreError> {
        context(&self.connection, id)
    }

    /// Writes session `id` as the lines of a `session.jsonl`.
    pub(crate) fn export(&self, id: i64, out: &mut impl Write) -> Result<(), StoreError> {
        let failed = |source: rusqlite::Error| StoreError::Context(source.into());
        // One transaction, so that the head is one of the entries written. It ends before the
        // writing, which a slow reader can hold up for long.
        let transaction = self.connection.unchecked_transaction().map_err(failed)?;
        let (uuid, cwd, created_at, system, tools, head): (
            String,
            String,
            i64,
            String,
            String,
            Option<i64>,
        ) = transaction
            .query_row(
                "select uuid, cwd, created_at, system, tools, head from session where id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .map_err(failed)?;
        let session = NewSession {
            id,
            uuid: Uuid::parse_str(&uuid).map_err(|source| StoreError::Context(source.into()))?,
            cwd: &cwd,
            system: &system,
            tools: &tools,
        };
        let mut lines: String = line::header(&session, seconds(created_at));
        let mut statement = transaction
            .prepare(
                "select id, parent, created_at, kind, body from entry where session = ?1 order by id",
            )
            .map_err(failed)?;
        let mut rows = statement.query([id]).map_err(failed)?;
        while let Some(row) = rows.next().map_err(failed)? {
            let kind: String = row.get(3).map_err(failed)?;
            let body: String = row.get(4).map_err(failed)?;
            let body: &RawValue = serde_json::from_str(&body).map_err(StoreError::Encode)?;
            let entry = line::Entry {
                parent: row.get(1).map_err(failed)?,
                kind: &kind,
                body,
            };
            let created_at = seconds(row.get(2).map_err(failed)?);
            lines.push_str(&line::entry(
                row.get(0).map_err(failed)?,
                created_at,
                &entry,
            ));
        }
        lines.extend(head.map(line::head));
        drop(rows);
        drop(statement);
        drop(transaction);
        out.write_all(lines.as_bytes()).map_err(StoreError::Write)
    }

    /// Deletes session `id` and its entries. Some of their bytes stay until [`Self::clean`].
    pub(crate) fn remove(&mut self, id: i64) -> Result<(), StoreError> {
        let failed = |source: rusqlite::Error| StoreError::Remove {
            id,
            source: source.into(),
        };
        // Checking foreign keys would read all entries for each one deleted, see docs/THINKING.md.
        // The pragma does nothing inside a transaction.
        self.connection
            .pragma_update(None, "foreign_keys", false)
            .map_err(failed)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        transaction
            .execute("delete from entry where session = ?1", [id])
            .map_err(failed)?;
        transaction
            .execute("delete from session where id = ?1", [id])
            .map_err(failed)?;
        transaction.commit().map_err(failed)
    }

    /// Writes the files again without what was deleted. Overwriting it instead would miss the
    /// copies that SQLite leaves in its pages when it moves entries.
    pub(crate) fn clean(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.connection.execute_batch("vacuum")?;
        // The old pages stay in the database until the WAL is copied over them.
        let blocked: bool =
            self.connection
                .query_row("pragma wal_checkpoint(truncate)", [], |row| row.get(0))?;
        if blocked {
            return Err("another process is reading the database".into());
        }
        Ok(())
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
        context(&self.connection, self.session)
    }

    /// The kind and body of an entry of the session, on the branch of the head or not.
    pub(crate) fn entry(&self, entry: i64) -> Result<Option<(String, String)>, StoreError> {
        self.connection
            .query_row(
                "select kind, body from entry where id = ?2 and session = ?1",
                [self.session, entry],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|source| StoreError::Context(source.into()))
    }

    /// Moves the head to `entry`. False when it is not one of the session.
    pub(crate) fn branch(&self, entry: i64) -> Result<bool, StoreError> {
        self.connection
            .execute(
                "update session set head = ?2 where id = ?1 \
                 and exists (select 1 from entry where id = ?2 and session = ?1)",
                [self.session, entry],
            )
            .map(|moved| moved == 1)
            .map_err(|source| StoreError::Append(source.into()))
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

/// The kind and body of each entry from the last compaction to the head of `session`, oldest first.
fn context(connection: &Connection, session: i64) -> Result<Vec<(String, String)>, StoreError> {
    let failed = |source: rusqlite::Error| StoreError::Context(source.into());
    let mut statement = connection.prepare(CONTEXT).map_err(failed)?;
    let rows = statement
        .query_map([session], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(failed)?;
    rows.collect::<Result<_, _>>().map_err(failed)
}

/// A time of the database, which is never before 1970.
fn seconds(time: i64) -> u64 {
    u64::try_from(time).unwrap_or_default()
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
    use std::{env, fs, process, time::Duration};

    use rusqlite::Connection;
    use uuid::Uuid;

    use super::{Database, VERSION, upgrade, v1};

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

    #[test]
    fn a_reader_that_blocks_the_cleaning_is_reported() {
        let path = env::temp_dir().join(format!("fi-clean-{}.db", process::id()));
        let database = Database::open(path.clone()).unwrap();
        database.connection.busy_timeout(Duration::ZERO).unwrap();
        let reader = Connection::open(&path).unwrap();
        reader
            .execute_batch("begin; select count(*) from session")
            .unwrap();
        assert!(database.clean().is_err());
        reader.execute_batch("commit").unwrap();
        database.clean().unwrap();
        drop((reader, database));
        fs::remove_file(&path).unwrap();
    }
}
