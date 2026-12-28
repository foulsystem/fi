//! The schema of `fi.db`: one module per version, each changing what the one before it left. A
//! released module never changes, so every database gets the same schema, new or old.

mod v1;
mod v2;

use rusqlite::{Connection, TransactionBehavior};

/// The version this fi reads, kept in `user_version`.
pub(crate) const VERSION: i64 = 2;

/// Brings a database up to date, an empty one included. Returns the version it has then: another
/// than [`VERSION`] if a newer fi wrote it.
pub(crate) fn upgrade(connection: &mut Connection) -> Result<i64, rusqlite::Error> {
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
